/*
 * test/unit/core/shm/arena.c - the pages of an arena of core/shm/arena.c: the region of a new segment is given back to the system, a grow charges its pool and makes its pages, a grow the
 * pool refuses makes none and charges nothing, and a cut gives the pages and the charge back.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/shm/arena.c"

#define SEG		((Size) 16 * SIFT_SHM_ARENA_STEP)

int			dynamic_shared_memory_type = DSM_IMPL_POSIX;
static Size pool_used;
static Size pool_room = 4 * SIFT_SHM_ARENA_STEP;

bool
sift_shm_reserve_shared(SiftShmPoolId pool, Size bytes)
{
	if (pool_used + bytes > pool_room)
		return false;
	pool_used += bytes;
	return true;
}

void
sift_shm_release_shared(SiftShmPoolId pool, Size bytes)
{
	pool_used -= bytes;
}

/* the pages of [at, at + len) the system holds */
static Size
resident(char *at, Size len)
{
	unsigned char vec[SEG / 4096];
	Size		n = 0;

	SIFT_CHECK(mincore(at, len, vec) == 0);
	for (Size i = 0; i < len / page_size(); i++)
		n += vec[i] & 1;
	return n * page_size();
}

int
main(void)
{
	char	   *seg = mmap(NULL, SEG, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
	SiftShmArena *a = (SiftShmArena *) seg;
	char	   *region = seg + SIFT_SHM_ARENA_STEP;
	const Size step = SIFT_SHM_ARENA_STEP;

	SIFT_CHECK(seg != MAP_FAILED);
	memset(seg, 1, SEG);
	sift_shm_arena_init(a, seg, step, SEG);
	SIFT_CHECKF(a->paged, "the shared memory of this system cannot give pages back");
	SIFT_CHECKF(pg_atomic_read_u64(&a->charged) == step, "a new arena is charged %zu, not its control", (Size) pg_atomic_read_u64(&a->charged));
	SIFT_CHECKF(resident(region, SEG - step) == 0, "the region of a new arena keeps %zu bytes", resident(region, SEG - step));

	SIFT_CHECK(sift_shm_arena_grow(a, SIFT_SHM_COL_DICT, region, 3 * step));
	SIFT_CHECKF(pool_used == 3 * step && pg_atomic_read_u64(&a->charged) == 4 * step, "a grow charged %zu", pool_used);
	SIFT_CHECKF(resident(region, 3 * step) == 3 * step, "a grow made %zu bytes", resident(region, 3 * step));
	memset(region, 7, step);

	SIFT_CHECKF(!sift_shm_arena_grow(a, SIFT_SHM_COL_DICT, region + 3 * step, 2 * step), "a grow past the room of the pool was taken");
	SIFT_CHECKF(pool_used == 3 * step && resident(region + 3 * step, 2 * step) == 0, "a refused grow charged %zu, made %zu", pool_used, resident(region + 3 * step, 2 * step));

	SIFT_CHECKF(sift_shm_arena_cut(a, SIFT_SHM_COL_DICT, region + step, 2 * step) == 2 * step, "a cut gave back other than it was asked");
	SIFT_CHECKF(pool_used == step && pg_atomic_read_u64(&a->charged) == 2 * step, "a cut left %zu charged", pool_used);
	SIFT_CHECKF(resident(region, step) == step && resident(region + step, 2 * step) == 0, "a cut kept %zu bytes past the step kept", resident(region + step, 2 * step));
	SIFT_CHECKF(region[step - 1] == 7, "a cut lost the bytes before it");
	munmap(seg, SEG);
	return sift_check_summary();
}
