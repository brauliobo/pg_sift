/*
 * test/unit/agg/win/partsort.c - limit_partition spills instead of qsort-per-row thrashing when keep = cap - 1.
 */
#include "postgres.h"

#include "agg/win/partsort.c"
#include "test/common/check.h"
#include "test/common/pgshim.h"

struct SiftWinSpill
{
	int			dummy;
};

static int	spill_puts;
static SiftWinSpill fake_spill;

SiftWinSpill *
sift_win_spill_begin(MemoryContext cx, const SiftWinPsSpec *spec, uint64 max_bytes)
{
	spill_puts = 0;
	return &fake_spill;
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

void
sift_win_spill_put(SiftWinSpill *sp, uint64 tag, const uint8 *state, const char *const *cell)
{
	spill_puts++;
}

void
sift_win_spill_sort(SiftWinSpill *sp)
{
}

uint16
sift_win_spill_read(SiftWinSpill *sp, uint16 n, SiftWinSpillOut *out)
{
	return 0;
}

void
sift_win_spill_end(SiftWinSpill *sp)
{
}

static bool
dummy_next(SiftAggSource *s, SiftAggBatch *out)
{
	return false;
}

static void
dummy_close(SiftAggSource *s)
{
}

static void
test_keep_near_cap_spills_without_thrash(void)
{
	SiftAggSource dummy = {.next = dummy_next,.close = dummy_close};
	SiftWinPsSpec spec = {.ncols = 1,.n_ord = 1,.ord = (SiftWinPsKey[1]) {{0}},.type = {SVEC_I64},.keep = PS_MIN_CAP - 1,.max_bytes = 200000};
	PartSort   *ps;

	spec.ord[0] = (SiftWinPsKey) {.slot = 0};
	ps = (PartSort *) sift_win_partsort_open(CurrentMemoryContext, &dummy, &spec);
	resize(ps, PS_MIN_CAP);
	for (uint32 i = 0; i < PS_MIN_CAP; i++)
	{
		ps->col[0].valid[i] = SIFT_CELL_STATE_VALUE;
		((int64 *) ps->col[0].data)[i] = (int64) i;
		ps->tag[i] = i;
	}
	ps->n = PS_MIN_CAP;
	ps->bytes = spec.max_bytes + 1;
	limit_partition(ps);
	SIFT_CHECK(ps->sp != NULL && spill_puts == PS_MIN_CAP - 1);
	ps_close(&ps->src);
	pgshim_reset();
}

static void
test_keep_half_cap_stays_in_memory(void)
{
	SiftAggSource dummy = {.next = dummy_next,.close = dummy_close};
	SiftWinPsSpec spec = {.ncols = 1,.n_ord = 1,.ord = (SiftWinPsKey[1]) {{0}},.type = {SVEC_I64},.keep = PS_MIN_CAP / 2,.max_bytes = 200000};
	PartSort   *ps;

	spec.ord[0] = (SiftWinPsKey) {.slot = 0};
	ps = (PartSort *) sift_win_partsort_open(CurrentMemoryContext, &dummy, &spec);
	resize(ps, PS_MIN_CAP);
	for (uint32 i = 0; i < PS_MIN_CAP; i++)
	{
		ps->col[0].valid[i] = SIFT_CELL_STATE_VALUE;
		((int64 *) ps->col[0].data)[i] = (int64) i;
		ps->tag[i] = i;
	}
	ps->n = PS_MIN_CAP;
	ps->bytes = spec.max_bytes + 1;
	limit_partition(ps);
	SIFT_CHECK(ps->sp == NULL && ps->n == PS_MIN_CAP / 2);
	ps_close(&ps->src);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_keep_near_cap_spills_without_thrash();
	test_keep_half_cap_stays_in_memory();
	return sift_check_summary();
}
