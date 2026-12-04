/*
 * test/unit/core/alloc_simd.c - a grow that runs out of memory leaves its buffer whole (core/alloc_simd.h, bm25/analyze/memo.h): each allocation of a grow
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

#include "core/alloc_simd.h"
#include "bm25/analyze/memo.h"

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
