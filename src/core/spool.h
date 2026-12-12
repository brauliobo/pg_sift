/*
 * core/spool.h - a byte spool in memory up to its share of maintenance_work_mem, the bytes beyond that share in a temporary file.
 * The small sections a segment writer produces out of order (dictionary, live rows, field lengths, INCLUDE records) are written
 * and read once, front to back: they cost no temporary file unless the segment is large.
 */
#ifndef SIFT_CORE_SPOOL_H
#define SIFT_CORE_SPOOL_H

#include "core/host.h"

typedef struct SiftSpool SiftSpool;

typedef struct SiftSpoolPool
{
	Size		budget;
	Size		used;
} SiftSpoolPool;

typedef struct SiftSpoolArena
{
	slock_t		lock;
	Size		next;
	Size		free;
	pg_atomic_uint64 live;		/* bytes of blocks a spool still holds */
	Size		nblocks;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} SiftSpoolArena;

typedef struct SiftSpoolRef
{
	uint64		len;
	uint64		mem;
	Size		first;
} SiftSpoolRef;

extern Size sift_spool_arena_size(Size budget);
extern void sift_spool_arena_init(SiftSpoolArena *arena, Size budget);
extern Size sift_spool_arena_used(SiftSpoolArena *arena);
extern Size sift_spool_arena_free(SiftSpoolArena *arena);
extern SiftSpool *sift_spool_budget(Size budget);
extern SiftSpool *sift_spool_pool(SiftSpoolPool *pool);
extern SiftSpool *sift_spool_shared(SiftSpoolArena *arena, FileSet *fs, const char *name);
extern Size sift_spool_resident(SiftSpoolRef ref);
extern void sift_spool_limit_resident(SiftSpool *sp, Size bytes);
extern SiftSpool *sift_spool_open(SiftSpoolArena *arena, FileSet *fs, const char *name, SiftSpoolRef ref);
extern SiftSpoolRef sift_spool_export(SiftSpool *sp);
extern void sift_spool_delete(SiftSpoolArena *arena, FileSet *fs, const char *name, SiftSpoolRef ref);
extern void sift_spool_seek(SiftSpool *sp, uint64 pos);
extern void sift_spool_skip(SiftSpool *sp, Size len);

/* An empty spool in the current memory context */
extern SiftSpool *sift_spool_begin(void);
extern void sift_spool_write(SiftSpool *sp, const void *data, Size len);
extern uint64 sift_spool_len(const SiftSpool *sp);
extern uint64 sift_spool_temp_bytes(const SiftSpool *sp);
extern bool sift_spool_spilled(const SiftSpool *sp);
/* The next read starts at the first byte, and the spool is not written to after */
extern void sift_spool_rewind(SiftSpool *sp);
/* The next len bytes; fewer than len left is an error */
extern void sift_spool_read(SiftSpool *sp, void *dst, Size len);
extern void sift_spool_close(SiftSpool *sp);

#endif
