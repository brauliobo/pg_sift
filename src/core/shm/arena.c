/*
 * core/shm/arena.c - see arena.h.
 */
#include "postgres.h"

#include <sys/mman.h>
#include <unistd.h>

#include "storage/dsm_impl.h"

#include "core/shm/arena.h"

#if defined(MADV_REMOVE) && defined(MADV_POPULATE_WRITE)
static Size
page_size(void)
{
	static Size page;

	if (page == 0)
		page = (Size) sysconf(_SC_PAGESIZE);
	return page;
}

/* the shared memory of the segments gives pages back (MADV_REMOVE) and makes them without a SIGBUS where there is no memory (MADV_POPULATE_WRITE, Linux 5.14) */
static bool
arena_paged(void)
{
	static int	paged = -1;

	if (paged < 0)
	{
		void	   *p = MAP_FAILED;

		if (dynamic_shared_memory_type == DSM_IMPL_POSIX || dynamic_shared_memory_type == DSM_IMPL_SYSV)
			p = mmap(NULL, page_size(), PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
		paged = p != MAP_FAILED && madvise(p, page_size(), MADV_POPULATE_WRITE) == 0 && madvise(p, page_size(), MADV_REMOVE) == 0;
		if (p != MAP_FAILED)
			munmap(p, page_size());
	}
	return paged;
}

/* the whole pages of [at, at + len): the bytes past the last one stay */
static void
punch(char *at, Size len)
{
	char	   *from = (char *) TYPEALIGN(page_size(), at);
	char	   *to = (char *) TYPEALIGN_DOWN(page_size(), at + len);

	if (to > from && madvise(from, to - from, MADV_REMOVE) != 0)
		ereport(ERROR, (errcode(ERRCODE_SYSTEM_ERROR), errmsg("sift: could not give back %zu bytes of shared memory: %m", (Size) (to - from))));
}

static bool
populate(char *at, Size len)
{
	char	   *from = (char *) TYPEALIGN_DOWN(page_size(), at);

	return madvise(from, at + len - from, MADV_POPULATE_WRITE) == 0;
}
#else
static bool
arena_paged(void)
{
	return false;
}

static void
punch(char *at, Size len)
{
}

static bool
populate(char *at, Size len)
{
	return true;
}
#endif

Size
sift_shm_arena_resident(Size region, Size size)
{
	return arena_paged() ? region : size;
}

void
sift_shm_arena_init(SiftShmArena *a, char *seg, Size region, Size size)
{
	a->paged = arena_paged();
	pg_atomic_init_u64(&a->charged, sift_shm_arena_resident(region, size));
	if (a->paged)
		punch(seg + region, size - region);
}

bool
sift_shm_arena_grow(SiftShmArena *a, SiftShmPoolId pool, char *at, Size len)
{
	if (!a->paged)
		return true;
	if (!sift_shm_reserve_shared(pool, len))
		return false;
	if (!populate(at, len))
	{
		sift_shm_release_shared(pool, len);
		return false;
	}
	pg_atomic_fetch_add_u64(&a->charged, len);
	return true;
}

Size
sift_shm_arena_cut(SiftShmArena *a, SiftShmPoolId pool, char *at, Size len)
{
	if (!a->paged || len == 0)
		return 0;
	punch(at, len);
	pg_atomic_fetch_sub_u64(&a->charged, len);
	sift_shm_release_shared(pool, len);
	return len;
}
