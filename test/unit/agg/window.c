/*
 * test/unit/agg/window.c - the ring of held rows of agg/window.c: it grows while one palloc holds it and work_mem has room, and spills its rows past that, at any work_mem.
 */
#include "postgres.h"

#include "agg/window.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

static SiftWindowExec *
range_window(uint64 max_bytes)
{
	SiftWindowSpec spec = {.mode = SWIN_MODE_WINDOW,.n_part = 1,.n_ord = 1,.n_funcs = 1,.limit = SIFT_WIN_NO_LIMIT};

	spec.funcs[0] = (SiftWinFuncSpec) {.kind = SWIN_COUNT_STAR,.range_frame = true};
	return sift_window_create(CurrentMemoryContext, &spec, max_bytes, NULL, NULL, NULL, NULL, NULL);
}

static void
test_ring_grows(void)
{
	SiftWindowExec *w = range_window(UINT64CONST(4) << 30);
	const uint32 cap = w->cap;

	grow_ring(w);
	SIFT_CHECK(w->cap == 2 * cap && w->spill == NULL);
	sift_window_free(w);
}

static void
test_ring_past_max_alloc_spills(void)
{
	SiftWindowExec *w = range_window(UINT64CONST(4) << 30);
	const uint32 cap = pg_nextpower2_32(MaxAllocSize / w->row_size + 1) / 2;

	w->cap = cap;
	grow_ring(w);
	SIFT_CHECK(w->cap == cap && w->spill != NULL);
	w->cap = 1U << 31;
	grow_ring(w);
	SIFT_CHECK(w->cap == 1U << 31 && w->spill != NULL);
	sift_window_free(w);
}

int
main(void)
{
	pgshim_keep();
	if (unit_wants("window_ring_grows"))
		test_ring_grows();
	if (unit_wants("window_ring_max_alloc"))
		test_ring_past_max_alloc_spills();
	puts("window: ok");
	return 0;
}
