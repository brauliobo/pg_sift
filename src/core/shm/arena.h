/*
 * core/shm/arena.h - a fixed shared table whose pages are charged to its pool as they are touched.
 *
 * PostgreSQL allocates every page of a dynamic shared memory segment when it makes it. An arena gives back the pages of its region at creation and charges them to its pool
 * a step at a time as its owner grows into them (sift_shm_arena_grow); the owner gives a tail back under pressure (sift_shm_arena_cut, an evictor of the ledger). Where the
 * system cannot give pages back (another dynamic_shared_memory_type, an old kernel), the arena is charged whole and keeps its pages.
 */
#ifndef SIFT_SHM_ARENA_H
#define SIFT_SHM_ARENA_H

#include "postgres.h"
#include "port/atomics.h"

#include "core/shm/budget.h"

#define SIFT_SHM_ARENA_STEP		((Size) 64 * 1024)

/* the first bytes of the segment */
typedef struct SiftShmArena
{
	pg_atomic_uint64 charged;	/* the bytes of the segment its pool holds */
	bool		paged;
} SiftShmArena;

/* what a new segment of size bytes whose region starts at region is charged when it is made */
extern Size sift_shm_arena_resident(Size region, Size size);
/* the init of the segment (seg is its address) */
extern void sift_shm_arena_init(SiftShmArena *a, char *seg, Size region, Size size);
/* the len bytes at `at` are charged and their pages made: false when the pool has no room or the system no memory */
extern bool sift_shm_arena_grow(SiftShmArena *a, SiftShmPoolId pool, char *at, Size len);
/* the len bytes at `at`, which nothing uses, go back to the system and the pool: the bytes given back */
extern Size sift_shm_arena_cut(SiftShmArena *a, SiftShmPoolId pool, char *at, Size len);

#endif
