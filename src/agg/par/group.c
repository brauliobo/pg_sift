/*
 * agg/par/group.c - the parallel grouped aggregation of agg/par/group.h. Nothing here calls the server: the memory of a thread is its arenas, and what does not fit is an error code.
 */
#include "postgres.h"

#include <stdatomic.h>

#include "port/pg_bitutils.h"

#include "agg/par/group_key.h"
#include "core/par/topk.h"
#include "core/popcount.h"

#define NO_ROOM "parallel aggregation: the arena of a thread has no room for a batch"
#define TAB_FIRST			256
#define TAB_PART_MAX		16384

typedef struct SiftTopEnt
{
	const SiftParGroupRow *candidate;
	uint64		count;
	uint64		words[FLEXIBLE_ARRAY_MEMBER];
} SiftTopEnt;

typedef struct GroupWorker
{
	SiftCompact local;
	bool		radix;			/* its rows go to the partitions */
	SiftRadixOut raw;			/* the rows */
	SiftRadixOut pa;			/* partial aggregates: the groups a table gave up */
	SiftRadixOut fin;			/* no K: the groups it delivered, as partial aggregates, for the leader to hand to the consumer */
	SiftParTopK tk;
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) GroupWorker;

/* A flag a line apart from the next: the workers that end neighbouring partitions do not write the same cache line */
typedef union DoneFlag
{
	atomic_bool v;
	char		pad[PG_CACHE_LINE_SIZE];
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) DoneFlag;

struct SiftParGroup
{
	SiftParGroupSpec sp;
	SiftParGroupHooks hooks;
	SiftParArenas *ar;
	int			nw;
	SiftCompact proto;			/* the layout of every table of the run */
	atomic_bool radix;
	DoneFlag	done[SIFT_RADIX_PARTS];
	SiftArena	merge;			/* the K best of every thread, in order */
	GroupWorker *w;
};

static bool
fail_mem(SiftErr *err, const char *msg)
{
	sift_err_fill(err, SIFT_ERR_WORK_MEM, 0, 0, msg);
	return false;
}

static bool
fail_bug(SiftErr *err, const char *msg)
{
	sift_err_fill(err, SIFT_ERR_INVALID_PARAM, 0, 0, msg);
	return false;
}

typedef struct Walk
{
	SiftParGroup *g;
	int			t;
	SiftCompact *from;			/* the table that is walked */
	SiftCompact *to;			/* merge: where the groups go */
} Walk;

typedef bool (*WalkFn) (const Walk *wk, const SiftParGroupRow *r);

static bool
table_each(const Walk *wk, WalkFn fn)
{
	const SiftCompact *c = wk->from;
	SiftParGroupRow r;

	for (uint64 i = 0; i < c->cap; i++)
	{
		const uint64 *s = c->tab + i * c->sw;

		if (cmp_count(c, s) == 0)
			continue;
		pgk_slot_row(c, &wk->g->sp, s, &r);
		if (!fn(wk, &r))
			return false;
	}
	if (c->strm && cmp_count(c, c->null_group) != 0)
	{
		pgk_slot_row(c, &wk->g->sp, c->null_group, &r);
		return fn(wk, &r);
	}
	return true;
}

static bool
spill_row(const Walk *wk, const SiftParGroupRow *r)
{
	return pgk_put(wk->from, &wk->g->sp, &wk->g->w[wk->t].pa, true, r);
}

/* The rows fn writes to out for the groups of the walk: all of them, or none (false) */
static bool
radix_whole(SiftRadixOut *out, const Walk *wk, WalkFn fn)
{
	SiftRadixMark m;

	sift_radix_mark(out, &m);
	if (table_each(wk, fn))
		return true;
	sift_radix_rewind(out, &m);
	return false;
}

/* The groups of the table of a thread as partial aggregates in the partitions, and the thread goes on in the second regime: all of them or, with no room, none (false, nothing written) */
static bool
spill_local(SiftParGroup *g, int t, SiftErr *err)
{
	GroupWorker *w = &g->w[t];
	const Walk	wk = {.g = g,.t = t,.from = &w->local};

	if (!radix_whole(&w->pa, &wk, spill_row))
		return fail_mem(err, NO_ROOM);
	memset(w->local.tab, 0, w->local.cap * w->local.sw * sizeof(uint64));
	memset(w->local.null_group, 0, sizeof(w->local.null_group));
	w->local.count = 0;
	w->radix = true;
	atomic_store_explicit(&g->radix, true, memory_order_relaxed);
	return true;
}

/* Whether the arenas of the thread hold the batch whole: no row of it is folded before the others are sure to be */
static bool
batch_room(SiftParGroup *g, int t, const SiftParGroupBatch *b, SiftErr *err)
{
	GroupWorker *w = &g->w[t];
	const SiftParGroupSpec *sp = &g->sp;
	Size		strbytes;
	const uint64 bytes = pgk_batch_bytes(sp, b, &strbytes);

	if (!w->radix && w->local.count > SIFT_PAR_GROUP_LOW && !spill_local(g, t, err))
		return false;
	if (w->radix)
		return sift_radix_fits(&w->raw, bytes) || fail_mem(err, NO_ROOM);
	if (!cmp_reserve(&w->local, b->n, UINT64_MAX))
		return fail_mem(err, NO_ROOM);
	if (w->local.strm)
		return sstr_put(&w->local, NULL, strbytes) || fail_mem(err, NO_ROOM);
	return !sp->strs || cmp_intern_reserve(&w->local, b->n * sift_pc64(sp->strs), strbytes) || fail_mem(err, NO_ROOM);
}

#define WORDS_CHUNK		32

/* cmp_key_hash of a table of nk words, no text */
static inline uint64
words_hash(const uint64 *k, uint32 nk, bool cnt_hi)
{
	uint64		h;

	if (nk == 1)
		return sift_aggk_hash1(k[0]);
	if (nk == 2)
		return sift_aggk_hash1(k[0] ^ sift_aggk_hash1(cnt_hi ? (uint32) k[1] : k[1]));
	h = sift_aggk_hash1(k[nk - 1]);
	for (int i = nk - 2; i >= 0; i--)
		h = sift_aggk_hash1(k[i] ^ h);
	return h;
}

/* The rows of integer keys of a batch to the partitions: the record of a row is its key words and arguments, in the partition of the hash of its key (nk and nsum are constants in the callers that matter) */
static inline __attribute__((always_inline)) bool
scatter_n(SiftParGroup *g, GroupWorker *w, const SiftParGroupBatch *b, const uint32 nk, const uint32 nsum)
{
	const uint32 words = pgk_word_rec_size(&g->sp, false) / 8;
	const bool	cnt_hi = w->local.cnt_hi;

	for (uint32 base = 0; base < b->n; base += WORDS_CHUNK)
	{
		const uint32 m = Min(WORDS_CHUNK, b->n - base);
		uint64		h[WORDS_CHUNK];

		for (uint32 i = 0; i < m; i++)
		{
			uint64		k[SIFT_PAR_GROUP_KEY_WORDS];

			for (uint32 j = 0; j < nk; j++)
				k[j] = b->key[j][base + i];
			h[i] = words_hash(k, nk, cnt_hi);
		}
		for (uint32 i = 0; i < m; i++)
		{
			uint64	   *rec = sift_radix_reserve(&w->raw, sift_radix_part(h[i]), 8 * words);
			uint32		n = 0;

			if (rec == NULL)
				return false;
			for (uint32 j = 0; j < nk; j++)
				rec[n++] = b->key[j][base + i];
			for (uint32 q = 0; q < nsum; q++)
				rec[n++] = b->arg[q][base + i];
			for (; n < words; n++)
				rec[n] = 0;
		}
	}
	return true;
}

static bool
scatter_words(SiftParGroup *g, GroupWorker *w, const SiftParGroupBatch *b)
{
	const uint32 nk = g->sp.nk,
				nsum = g->sp.nsum;

	if (nk == 2 && nsum == 1)
		return scatter_n(g, w, b, 2, 1);
	if (nk == 2 && nsum == 2)
		return scatter_n(g, w, b, 2, 2);
	if (nk == 1 && nsum == 1)
		return scatter_n(g, w, b, 1, 1);
	if (nk == 1 && nsum == 0)
		return scatter_n(g, w, b, 1, 0);
	return scatter_n(g, w, b, nk, nsum);
}

static void
load_row(const SiftParGroupSpec *sp, const SiftParGroupBatch *b, uint32 i, SiftParGroupRow *r)
{
	for (int j = 0; j < sp->nk; j++)
		if (sift_par_group_is_str(sp, j))
			r->str[j] = b->str[j][i];
		else
			r->key[j] = b->key[j][i];
	for (int m = 0; m < sp->nsum; m++)
		r->sum[m] = b->arg[m][i];
}

static bool
fold_batch(SiftParGroup *g, int t, const SiftParGroupBatch *b)
{
	GroupWorker *w = &g->w[t];
	const SiftParGroupSpec *sp = &g->sp;
	SiftParGroupRow r = {.count = 1};

	if (w->radix && !sp->strs)
		return scatter_words(g, w, b);
	for (uint32 i = 0; i < b->n; i++)
	{
		load_row(sp, b, i, &r);
		if (w->radix ? !pgk_put(&w->local, sp, &w->raw, false, &r) : !pgk_add(&w->local, sp, &r, NULL))
			return false;
	}
	return true;
}

static bool
group_phase1(void *vg, int t, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err)
{
	SiftParGroup *g = vg;
	SiftParGroupBatch b = {0};
	bool		ok;

	*done = 0;
	if (!g->hooks.fill(g->hooks.arg, t, lo, hi, scratch, &b, err))
		return false;
	if (b.n == 0)
		return true;
	ok = batch_room(g, t, &b, err) && (fold_batch(g, t, &b) || fail_bug(err, "parallel aggregation: a batch that fits did not fit"));
	sift_radix_publish();
	return ok;
}

static SiftParGroupKey
top_ent_key(const SiftParGroupSpec *sp, const SiftTopEnt *e)
{
	const SiftParGroupRow *r = e->candidate;

	if (r != NULL)
		return (SiftParGroupKey) {r->key, r->str};
	return (SiftParGroupKey) {e->words, (const SiftStrRef *) (e->words + sp->nk + sp->nsum)};
}

static inline int64
metric_of(const SiftParGroupSpec *sp, const SiftTopEnt *e)
{
	const uint64 *sum = e->candidate != NULL ? e->candidate->sum : e->words + sp->nk;

	return sp->order == SIFT_PAR_GROUP_BY_KEY ? 0 : (int64) (sp->order == 0 ? e->count : sum[sp->order - 1]);
}

/* whether a ranks before b: the metric, then the key (a total order, so the K best do not depend on the threads) */
static bool
ent_better(const void *a, const void *b, const void *ctx)
{
	const SiftParGroupSpec *sp = ctx;
	const SiftTopEnt *x = a,
			   *y = b;
	const int64 mx = metric_of(sp, x),
				my = metric_of(sp, y);

	if (mx != my)
		return sp->desc ? mx > my : mx < my;
	return pgk_cmp(sp, top_ent_key(sp, x), top_ent_key(sp, y)) < 0;
}

static size_t
top_ent_bytes(const SiftParGroupSpec *sp)
{
	const size_t bytes = offsetof(SiftTopEnt, words) + (sp->nk + sp->nsum) * sizeof(uint64);

	return sp->strs ? MAXALIGN(bytes + sp->nk * (sizeof(SiftStrRef) + sizeof(uint32))) : bytes;
}

static bool
ent_store(void *dst, const void *cand, SiftParTopK *tk)
{
	const SiftParGroupSpec *sp = tk->ctx;
	const SiftParGroupRow *r = ((const SiftTopEnt *) cand)->candidate;
	SiftTopEnt *e = dst;
	uint64	   *sum = e->words + sp->nk;
	SiftStrRef *str = (SiftStrRef *) (sum + sp->nsum);

	if (sp->strs)
	{
		uint32	   *cap = (uint32 *) (str + sp->nk);

		for (int j = 0; j < sp->nk; j++)
		{
			if (!sift_par_group_is_str(sp, j))
				continue;
			str[j].len = r->str[j].len;
			if (str[j].len == SIFT_STR_NULL)
				continue;
			if (str[j].p == NULL || str[j].len > cap[j])
			{
				const uint64 bytes = pg_nextpower2_64(Max(64, str[j].len));
				uint8	   *p = bytes <= PG_UINT32_MAX ? sift_arena_alloc(&tk->str, bytes, 8) : NULL;

				if (p == NULL)
					return false;
				str[j].p = p;
				cap[j] = (uint32) bytes;
			}
			if (str[j].len > 0)
				memcpy((void *) str[j].p, r->str[j].p, str[j].len);
		}
	}
	memcpy(e->words, r->key, sp->nk * sizeof(uint64));
	memcpy(sum, r->sum, sp->nsum * sizeof(uint64));
	e->candidate = NULL;
	e->count = r->count;
	return true;
}

static bool
deliver_row(const Walk *wk, const SiftParGroupRow *r)
{
	SiftParGroup *g = wk->g;

	if (g->sp.topk == 0)
		return pgk_put(wk->from, &g->sp, &g->w[wk->t].fin, true, r);
	return sift_par_topk_offer(&g->w[wk->t].tk, &(SiftTopEnt) {.candidate = r,.count = r->count});
}

static bool
merge_row(const Walk *wk, const SiftParGroupRow *r)
{
	return pgk_add(wk->to, &wk->g->sp, r, NULL);
}

/* The groups of a table to the consumer: offered to the K best or, with no K, all of them to the thread's stream for the leader, or none when the stream has no room (nothing is written) */
static bool
deliver_table(const Walk *wk)
{
	return wk->g->sp.topk != 0 ? table_each(wk, deliver_row) : radix_whole(&wk->g->w[wk->t].fin, wk, deliver_row);
}

/* the table of a partition or a merge, in the work arena of thread t, for about `groups` groups */
static bool
tab_open(SiftParGroup *g, SiftCompact *tab, SiftArena *work, uint64 groups)
{
	*tab = g->proto;
	tab->arena = work;
	return cmp_init(tab, pg_nextpower2_64(Max(TAB_FIRST, Min(groups, TAB_PART_MAX) * 2)));
}

static bool
group_prepare(void *vg, int t, SiftErr *err)
{
	SiftParGroup *g = vg;

	const bool ok = !atomic_load_explicit(&g->radix, memory_order_relaxed) || g->w[t].radix || spill_local(g, t, err);

	sift_radix_publish();
	return ok;
}

static bool
group_seal(void *vg, uint32 *nparts, SiftErr *err)
{
	SiftParGroup *g = vg;
	SiftArena  *work = &g->ar->w[0].work;
	const SiftArenaMark mark = sift_arena_mark(work);
	SiftCompact m;
	Walk		wk = {.g = g,.to = &m};
	uint64		groups = 0;
	bool		ok;

	*nparts = 0;
	if (atomic_load_explicit(&g->radix, memory_order_relaxed))
	{
		*nparts = SIFT_RADIX_PARTS;
		sift_radix_publish();
		return true;
	}
	for (int t = 0; t < g->nw; t++)
		groups = Max(groups, g->w[t].local.count);
	ok = tab_open(g, &m, work, groups);
	for (int t = 0; ok && t < g->nw; t++)
	{
		wk.from = &g->w[t].local;
		ok = table_each(&wk, merge_row);
	}
	wk.from = &m;
	ok = ok && deliver_table(&wk);
	sift_arena_rewind(work, mark);
	return ok || fail_mem(err, "parallel aggregation: the arena of the merge is full");
}

typedef struct Fold
{
	const SiftParGroupSpec *sp;
	SiftCompact *tab;
	bool		partial;
} Fold;

#define FOLD_CHUNK		16

/* the slot of the key words w, made when the key is new (cmp_find of a table of nk words and no text) */
static inline __attribute__((always_inline)) uint64 *
find_words(SiftCompact *c, uint64 h, const uint64 *w, const uint32 nk)
{
	uint64	   *const tab = c->tab;
	const uint64 mask = c->mask,
				last = c->last_mask;
	const uint32 sw = c->sw,
				cw = c->cw,
				cshift = c->cshift;

	for (uint64 i = h & mask;; i = (i + 1) & mask)
	{
		uint64	   *s = tab + i * sw;
		uint32		j = 0;

		if ((s[cw] >> cshift) == 0)
		{
			for (; j < nk; j++)
				s[j] = w[j];
			c->count++;
			return s;
		}
		while (j < nk - 1 && s[j] == w[j])
			j++;
		if (j == nk - 1 && ((s[j] ^ w[j]) & last) == 0)
			return s;
	}
}

/* the records of words only of a chunk: the table has room for all of them at once, and each is found and folded where it is; the slots of a few records are asked for ahead */
static inline __attribute__((always_inline)) bool
fold_words_n(const Fold *f, const uint8 *b, uint32 len, const uint32 nk, const uint32 nsum, const bool partial)
{
	SiftCompact *c = f->tab;
	const uint32 rb = pgk_word_rec_size(f->sp, partial);
	const bool	cnt_hi = c->cnt_hi;
	const uint32 nrec = len / rb;
	const uint32 sum0 = c->sum0,
				cw = c->cw,
				cshift = c->cshift;

	if (!cmp_reserve(c, nrec, UINT64_MAX))
		return false;
	for (uint32 base = 0; base < nrec; base += FOLD_CHUNK)
	{
		const uint32 m = Min(FOLD_CHUNK, nrec - base);
		uint64		h[FOLD_CHUNK];

		for (uint32 i = 0; i < m; i++)
		{
			h[i] = words_hash((const uint64 *) (b + (base + i) * rb), nk, cnt_hi);
			__builtin_prefetch(c->tab + (h[i] & c->mask) * c->sw, 1);
		}
		for (uint32 i = 0; i < m; i++)
		{
			const uint64 *w = (const uint64 *) (b + (base + i) * rb);
			uint64	   *s = find_words(c, h[i], w, nk);

			s[cw] += (partial ? w[nk] : 1) << cshift;
			if (f->sp->wide_sums == 0)
			{
				for (uint32 q = 0; q < nsum; q++)
					s[sum0 + q] += w[nk + partial + q];
			}
			else
			{
				for (uint32 q = 0; q < nsum;)
					if ((f->sp->wide_sums >> q) & 1)
					{
						const uint64 lo = s[sum0 + q] + w[nk + partial + q];

						s[sum0 + q + 1] += w[nk + partial + q + 1] + (lo < s[sum0 + q]);
						s[sum0 + q] = lo;
						q += 2;
					}
					else
					{
						s[sum0 + q] += w[nk + partial + q];
						q++;
					}
			}
		}
	}
	return true;
}

#define FOLD_CASE(nk_, nsum_) \
	if (nk == nk_ && nsum == nsum_) \
		return f->partial ? fold_words_n(f, b, len, nk_, nsum_, true) : fold_words_n(f, b, len, nk_, nsum_, false)

static bool
fold_words(const Fold *f, const uint8 *b, uint32 len)
{
	const uint32 nk = f->sp->nk,
				nsum = f->sp->nsum;

	FOLD_CASE(2, 1);
	FOLD_CASE(2, 2);
	FOLD_CASE(1, 1);
	FOLD_CASE(1, 0);
	return fold_words_n(f, b, len, nk, nsum, f->partial);
}

/* the records of a chunk, each as its table takes it */
static bool
fold_chunk(void *arg, const uint8 *b, uint32 len)
{
	const Fold *f = arg;

	if (!f->sp->strs && f->sp->float_sums == 0 && sift_par_group_minmax_mask(f->sp) == 0)
		return fold_words(f, b, len);
	for (uint32 off = 0; off < len;)
	{
		SiftParGroupRow r;
		uint32		h32[SIFT_PAR_GROUP_MAX_KEYS];

		off += pgk_parse(f->sp, f->partial, b + off, &r, h32);
		if (!pgk_add(f->tab, f->sp, &r, h32))
			return false;
	}
	return true;
}

static bool
fold_partition(SiftParGroup *g, uint32 part, SiftCompact *tab, SiftArena *work)
{
	Fold		f = {.sp = &g->sp,.tab = tab};
	uint64		bound = 0;

	for (int v = 0; v < g->nw; v++)
		bound += sift_radix_nrec(&g->w[v].raw, part) + sift_radix_nrec(&g->w[v].pa, part);
	if (!tab_open(g, tab, work, bound))
		return false;
	for (int v = 0; v < g->nw; v++)
	{
		f.partial = false;
		if (!sift_radix_scan(&g->w[v].raw, part, fold_chunk, &f))
			return false;
		f.partial = true;
		if (!sift_radix_scan(&g->w[v].pa, part, fold_chunk, &f))
			return false;
	}
	return true;
}

static bool
group_phase2(void *vg, int t, uint32 part, SiftArena *work, SiftErr *err)
{
	SiftParGroup *g = vg;
	SiftCompact tab;
	Walk		wk = {.g = g,.t = t,.from = &tab};
	bool		ok;

	ok = fold_partition(g, part, &tab, work) && deliver_table(&wk);
	sift_radix_publish();
	if (!ok)
		return fail_mem(err, "parallel aggregation: the arena of a partition is full");
	atomic_store_explicit(&g->done[part].v, true, memory_order_release);
	return true;
}

static void flush_fin(const SiftParGroup *g);

static void
group_finish(void *vg)
{
	SiftParGroup *g = vg;
	SiftParTopK *heap[SIFT_PAR_MAX_THREADS] = {0};
	const void **sorted;
	uint32		n;
	bool		merged;

	if (g->sp.topk == 0)
	{
		flush_fin(g);
		return;
	}
	for (int t = 0; t < g->nw; t++)
		heap[t] = &g->w[t].tk;
	sift_arena_reset(&g->merge);
	merged = sift_par_topk_merge(heap, g->nw, &g->merge, &sorted, &n);
	SIFT_INVARIANT(merged, "parallel aggregation: the arena of the K best was made too small");
	for (uint32 i = 0; i < n; i++)
	{
		const SiftTopEnt *e = sorted[i];
		const SiftParGroupKey key = top_ent_key(&g->sp, e);
		SiftParGroupRow row = {.count = e->count};

		memcpy(row.key, key.word, g->sp.nk * sizeof(uint64));
		memcpy(row.sum, e->words + g->sp.nk, g->sp.nsum * sizeof(uint64));
		if (g->sp.strs)
			memcpy(row.str, key.str, (g->sp.nk - g->sp.has_knulls) * sizeof(SiftStrRef));
		g->hooks.emit(g->hooks.arg, 0, &row);
	}
}

uint64
sift_par_group_records(const SiftParGroup *g)
{
	uint64		n = 0;

	for (int t = 0; t < g->nw; t++)
		for (uint32 p = 0; p < SIFT_RADIX_PARTS; p++)
			n += sift_radix_nrec(&g->w[t].fin, p);
	return n;
}

static bool
drain_row(const Walk *wk, const SiftParGroupRow *r)
{
	wk->g->hooks.emit(wk->g->hooks.arg, wk->t, r);
	return true;
}

typedef struct Drain
{
	const SiftParGroup *g;
	int			worker;
	bool		partial;
} Drain;

static bool
drain_chunk(void *arg, const uint8 *b, uint32 len)
{
	const Drain *d = arg;

	for (uint32 off = 0; off < len;)
	{
		SiftParGroupRow row = {0};
		uint32		h32[SIFT_PAR_GROUP_MAX_KEYS];

		off += pgk_parse(&d->g->sp, d->partial, b + off, &row, h32);
		d->g->hooks.emit(d->g->hooks.arg, d->worker, &row);
	}
	return true;
}

/* The groups that the threads delivered, which no K held back, to the consumer */
static void
flush_fin(const SiftParGroup *g)
{
	for (int t = 0; t < g->nw; t++)
	{
		Drain		d = {.g = g,.worker = t,.partial = true};

		for (uint32 p = 0; p < SIFT_RADIX_PARTS; p++)
			sift_radix_scan(&g->w[t].fin, p, drain_chunk, &d);
	}
}

static void
group_overflow(void *vg, const SiftParRange *left, uint32 nleft)
{
	SiftParGroup *g = vg;

	if (g->sp.topk == 0)
		flush_fin(g);
	for (int v = 0; v < g->nw; v++)
	{
		const Walk	wk = {.g = g,.t = v,.from = &g->w[v].local};

		if (g->w[v].local.tab != NULL)
			table_each(&wk, drain_row);
	}
	for (uint32 p = 0; p < SIFT_RADIX_PARTS; p++)
	{
		if (g->sp.topk == 0 && atomic_load_explicit(&g->done[p].v, memory_order_acquire))
			continue;
		for (int v = 0; v < g->nw; v++)
		{
			Drain		d = {.g = g,.worker = v};

			sift_radix_scan(&g->w[v].raw, p, drain_chunk, &d);
			d.partial = true;
			sift_radix_scan(&g->w[v].pa, p, drain_chunk, &d);
		}
	}
	if (g->hooks.overflow != NULL)
		g->hooks.overflow(g->hooks.arg, left, nleft);
}

const SiftParOps sift_par_group_ops = {.phase1 = group_phase1,.prepare = group_prepare,.seal = group_seal,.phase2 = group_phase2,.finish = group_finish,.overflow_drain = group_overflow};

static bool
worker_open(SiftParGroup *g, int t, bool high_card, SiftErr *err)
{
	GroupWorker *w = &g->w[t];
	SiftArena  *state = &g->ar->w[t].state;
	SiftArena  *work = &g->ar->w[t].work;

	if (state->cap > UINT32_MAX - 8 || work->cap > UINT32_MAX - 8)
		return sift_err_fill(err, SIFT_ERR_UNSUPPORTED, t, 0, "parallel aggregation: an arena of 4 GB"), false;
	w->local = g->proto;
	w->local.arena = state;
	w->radix = high_card;
	sift_radix_init(&w->raw, state);
	sift_radix_init(&w->pa, state);
	sift_radix_init(&w->fin, state);
	if (g->sp.topk > 0 && !sift_par_topk_init(&w->tk, work, g->sp.topk, top_ent_bytes(&g->sp), g->sp.strs ? (work->cap - work->used) / 8 : 0, ent_better, ent_store, &g->sp))
		return fail_mem(err, "parallel aggregation: an arena is too small for its K best");
	if (!high_card && !cmp_init(&w->local, TAB_FIRST))
		return fail_mem(err, "parallel aggregation: an arena is too small for its first table");
	return true;
}

SiftParGroup *
sift_par_group_create(SiftParArenas *ar, const SiftParGroupSpec *spec, bool high_card, uint64 rows_bound, const SiftParGroupHooks *hooks, SiftErr *err)
{
	SiftArena  *boot = &ar->w[0].state;
	SiftParGroup *g;

	if (!sift_par_group_spec_holds(spec))
		return sift_err_fill(err, SIFT_ERR_INVALID_PARAM, spec->nk, spec->nsum, "parallel aggregation: invalid keys, sums, or K"), NULL;
	g = sift_arena_alloc0(boot, sizeof(SiftParGroup), PG_CACHE_LINE_SIZE);
	if (g != NULL)
		g->w = sift_arena_alloc0(boot, sizeof(GroupWorker) * ar->n, PG_CACHE_LINE_SIZE);
	if (g == NULL || g->w == NULL)
		return fail_mem(err, "parallel aggregation: no room for the state"), NULL;
	g->sp = *spec;
	g->hooks = *hooks;
	g->ar = ar;
	g->nw = ar->n;
	if (!pgk_layout(&g->proto, spec, rows_bound))
		return sift_err_fill(err, SIFT_ERR_UNSUPPORTED, spec->nk, spec->nsum, "parallel aggregation: no compact slot layout"), NULL;
	atomic_init(&g->radix, high_card);
	for (int p = 0; p < SIFT_RADIX_PARTS; p++)
		atomic_init(&g->done[p].v, false);
	if (spec->topk > 0)
	{
		const size_t bytes = 2 * (size_t) ar->n * spec->topk * sizeof(void *);
		uint8	   *p = sift_arena_alloc(boot, bytes, SIFT_ARENA_ALIGN);

		if (p == NULL)
			return fail_mem(err, "parallel aggregation: no room for the merge of the K best"), NULL;
		sift_arena_init(&g->merge, p, bytes);
	}
	for (int t = 0; t < g->nw; t++)
		if (!worker_open(g, t, high_card, err))
			return NULL;
	return g;
}
