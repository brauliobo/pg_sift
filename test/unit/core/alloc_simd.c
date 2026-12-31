/*
 * test/unit/core/alloc_simd.c - a grow that runs out of memory leaves its buffer whole (core/alloc_simd.h, test/unit/core/alloc_simd.c): each allocation of a grow
 * fails in turn (test/common/oom.h), and then the pointer is the old buffer, still live and as large as its capacity says, its contents and its zero pad kept,
 * and the next grow works. A memo of a stemmer whose table or arena fails to grow keeps answering every word it holds.
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/oom.h"

static inline void *
oom_alloc_aligned(MemoryContext c, Size n, Size align, int flags)
{
	oom_tick();
	return MemoryContextAllocAligned(c, n, align, flags);
}

static inline void *
oom_alloc_huge(MemoryContext c, Size n)
{
	oom_tick();
	return MemoryContextAllocHuge(c, n);
}

static inline void *
oom_repalloc_huge(void *p, Size n)
{
	oom_tick();
	return repalloc_huge(p, n);
}

#define MemoryContextAllocAligned(c, n, a, f)	oom_alloc_aligned(c, n, a, f)
#define MemoryContextAllocHuge(c, n)			oom_alloc_huge(c, n)
#define repalloc_huge(p, n)						oom_repalloc_huge(p, n)

#include "core/sift.h"
#include "core/host.h"

#include "bm25/query/query.h"

#define MEMO_MAX		(8 * 1024 * 1024)
#define MEMO_TAB0		4096
#define MEMO_STOP		0xFFFF

typedef struct StemMemo
{
	MemoryContext mcxt;
	char	   *arena;
	uint32		used;
	uint32		cap;
	uint32	   *tab;
	uint32		tabmask;
	uint32		nent;
	uint32		max;			/* arena bytes before the memo is dropped; 0: MEMO_MAX */
} StemMemo;

/* A stemmer rewrites w[0..n) in place and returns the new length, negative for a word it drops */
typedef int (*MemoStemFn) (void *ctx, char *w, int n);

static uint32
memo_hash(const char *w, int n)
{
	uint32		h = 2166136261u;

	for (int i = 0; i < n; i++)
		h = (h ^ (uint8) w[i]) * 16777619u;
	return h;
}

static void
memo_clear(StemMemo *m)
{
	m->used = 0;
	m->nent = 0;
	if (m->tab)
		memset(m->tab, 0, (m->tabmask + 1) * sizeof(uint32));
}

/* The table twice as large (MEMO_TAB0 the first time), the entries of the arena put back in it: the old one is freed once the new one is had */
static void
memo_grow_tab(StemMemo *m)
{
	const uint32 size = m->tab ? (m->tabmask + 1) * 2 : MEMO_TAB0,
				mask = size - 1;
	uint32	   *tab = MemoryContextAllocZero(m->mcxt, (Size) size * sizeof(uint32));

	for (uint32 off = 0; off < m->used;)
	{
		uint16		h[2];
		uint32		i;

		memcpy(h, m->arena + off, sizeof(h));
		i = memo_hash(m->arena + off + sizeof(h), h[0]) & mask;

		while (tab[i])
			i = (i + 1) & mask;
		tab[i] = off + 1;
		off += 4 + h[0] + (h[1] == MEMO_STOP ? 0 : h[1]);
	}
	if (m->tab)
		pfree(m->tab);
	m->tab = tab;
	m->tabmask = mask;
}

/* fn(ctx, w, n) through the memo; the answer in w, as fn gives it */
static inline int
memo_stem(StemMemo *m, MemoStemFn fn, void *ctx, char *w, int n)
{
	uint32		i;
	int			r;
	char		in[SIFT_MAX_TERM_BYTES + 16];
	uint16		hd[2];

	if (!m->tab || (m->nent + 1) * 2 > m->tabmask + 1)
		memo_grow_tab(m);
	i = memo_hash(w, n) & m->tabmask;
	for (; m->tab[i]; i = (i + 1) & m->tabmask)
	{
		const char *e = m->arena + m->tab[i] - 1;
		uint16		h[2];

		memcpy(h, e, sizeof(h));
		if (h[0] == n && memcmp(e + sizeof(h), w, n) == 0)
		{
			if (h[1] == MEMO_STOP)
				return -1;
			memcpy(w, e + sizeof(h) + n, h[1]);
			return h[1];
		}
	}
	memcpy(in, w, n);
	r = fn(ctx, w, n);
	if (m->used + 4 + n + Max(r, 0) > m->cap)
	{
		if (m->cap >= (m->max ? m->max : MEMO_MAX))
		{
			memo_clear(m);
			i = memo_hash(in, n) & m->tabmask;
			while (m->tab[i])
				i = (i + 1) & m->tabmask;
		}
		else
		{
			const uint32 cap = m->cap ? m->cap * 2 : 64 * 1024;

			sift_regrow_safe(m->mcxt, m->arena, m->cap, cap, 1);
		}
	}
	hd[0] = n;
	hd[1] = r < 0 ? MEMO_STOP : r;
	memcpy(m->arena + m->used, hd, 4);
	memcpy(m->arena + m->used + 4, in, n);
	if (r > 0)
		memcpy(m->arena + m->used + 4 + n, w, r);
	m->tab[i] = m->used + 1;
	m->used += 4 + n + Max(r, 0);
	m->nent++;
	return r;
}

#define PAD		64

typedef struct Win
{
	uint8	   *buf;
	uint32		cap;
	uint32		want;
	bool		keep;
} Win;

static void
win_grow(void *arg)
{
	Win		   *w = arg;
	const uint32 cap = w->want;

	if (w->keep)
		sift_regrow_safe(CurrentMemoryContext, w->buf, w->cap, cap, 1);
	else
		sift_window_grow_safe(CurrentMemoryContext, w->buf, w->cap, cap, 1, PAD, 64);
}

/* the buffer holds its cap bytes, the first `filled` of them 0x5A, and a window its zero pad */
static void
check_whole(const Win *w, uint32 filled)
{
	for (uint32 i = 0; i < filled; i++)
		SIFT_CHECK(w->buf[i] == 0x5A);
	memset(w->buf, 0x5A, w->cap);
	for (uint32 i = 0; !w->keep && i < PAD; i++)
		SIFT_CHECK(w->buf[w->cap + i] == 0);
}

static void
check_grow(bool keep)
{
	Win			w = {.keep = keep,.want = 100};

	SIFT_CHECK(pgshim_try(win_grow, &w) && w.cap == 100);
	check_whole(&w, 0);
	for (uint32 want = 1000; want <= 64000; want *= 4)
	{
		uint8	   *before = w.buf;
		const uint32 cap = w.cap;

		w.want = want;
		oom_after = 0;
		SIFT_CHECK(!pgshim_try(win_grow, &w) && pgshim_sqlstate == ERRCODE_OUT_OF_MEMORY);
		SIFT_CHECKF(w.buf == before && w.cap == cap, "%s: the failed grow to %u moved the buffer or its capacity", keep ? "regrow" : "window", want);
		check_whole(&w, keep ? cap : 0);
		oom_after = -1;
		SIFT_CHECK(pgshim_try(win_grow, &w) && w.cap == want);
		check_whole(&w, keep ? cap : 0);
	}
	pfree(w.buf);
}

static int
stem_upper(void *ctx, char *w, int n)
{
	for (int i = 0; i < n; i++)
		w[i] = (char) (w[i] - 32);
	return n;
}

typedef struct MemoRun
{
	StemMemo   *m;
	int			from;
	int			to;
} MemoRun;

static void
word_of(int i, char *w, int *n)
{
	snprintf(w, 32, "word%06d", i);
	*n = (int) strlen(w);
}

static void
memo_words(void *arg)
{
	MemoRun    *r = arg;

	for (int i = r->from; i < r->to; i++)
	{
		char		w[32];
		int			n;

		word_of(i, w, &n);
		SIFT_CHECK(memo_stem(r->m, stem_upper, NULL, w, n) == n);
		SIFT_CHECK(memcmp(w, "WORD", 4) == 0);
	}
}

/* every allocation of a memo fails once, in the order the words make them: each time the memo keeps answering all the words */
static void
check_memo(void)
{
	StemMemo	m = {.mcxt = CurrentMemoryContext};
	MemoRun		all = {.m = &m,.from = 0,.to = 9000};
	int			fails = 0;

	for (int next = 0; next < 9000; next++)
	{
		MemoRun		one = {.m = &m,.from = next,.to = next + 1};

		oom_allocs = 0;
		oom_after = 0;
		if (!pgshim_try(memo_words, &one))
		{
			fails++;
			oom_after = -1;
			SIFT_CHECK(m.used <= m.cap);
			all.to = next + 1;
			SIFT_CHECKF(pgshim_try(memo_words, &all), "the memo after a failed grow at word %d: %s", next, pgshim_errmsg);
		}
		oom_after = -1;
	}
	SIFT_CHECK(fails >= 3);
	pfree(m.tab);
	pfree(m.arena);
}

int
main(void)
{
	check_grow(false);
	check_grow(true);
	check_memo();
	return sift_check_summary();
}
