/*
 * test/unit/col/f2/cube/sdict_grow.c - the dictionary of a scope summary (col/f2/cube/sdict.c) keeps its slots and its arrays whole when an allocation of
 * their growth fails: the strings interned after the failure keep their codes and lengths.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/oom.h"

#include "col/f2/cube/sdict.c"

static SiftScopeDict *sdict_cur;

static void
run_intern(void *arg)
{
	const char *s = arg;

	sift_sdict_intern(sdict_cur, s, (uint32) strlen(s));
}

static void
intern_n(int from, int to)
{
	char		s[16];

	for (int i = from; i < to; i++)
	{
		snprintf(s, sizeof(s), "s%d", i);
		run_intern(s);
	}
}

static bool
intern_fails_at(int after, const char *s)
{
	bool		ok;

	oom_after = after;
	ok = pgshim_try(run_intern, (void *) s);
	oom_after = -1;
	return !ok && pgshim_sqlstate == ERRCODE_OUT_OF_MEMORY;
}

static void
test_sdict_oom_growth(void)
{
	SiftScopeDict d;
	bool		same = true;
	char		s[16];

	sdict_cur = &d;
	sift_sdict_init(&d, CurrentMemoryContext);
	intern_n(0, 32);
	SIFT_CHECKF(intern_fails_at(0, "s32"), "the 33rd string fails to rehash the slots");
	SIFT_CHECKF(d.n == 32, "the failed string takes no code (%u strings)", d.n);
	intern_n(32, 64);
	SIFT_CHECKF(d.n == 64 && d.cap == 64, "64 strings fill the arrays (%u of %u)", d.n, d.cap);
	SIFT_CHECKF(intern_fails_at(1, "s64"), "the 65th string fails to grow the lengths");
	SIFT_CHECKF(d.cap == 64, "the capacity stays that of the lengths (%u)", d.cap);
	intern_n(0, 300);
	for (uint32 c = 0; c < d.n; c++)
	{
		snprintf(s, sizeof(s), "s%u", c);
		same &= d.len[c] == strlen(s) && memcmp(d.str[c], s, d.len[c]) == 0 && sift_sdict_intern(&d, s, d.len[c]) == c;
	}
	SIFT_CHECKF(d.n == 300 && same, "every string keeps its code and length (%u strings)", d.n);
	pgshim_reset();
}

int
main(void)
{
	test_sdict_oom_growth();
	return sift_check_summary();
}
