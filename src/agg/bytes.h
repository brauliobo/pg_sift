/*
 * agg/bytes.h - a growing byte buffer, the form the keys of agg/distinct/distinct.h (the columns of a COUNT(DISTINCT) row) and of agg/argext/argext.h (the columns of an ORDER BY) are built in.
 */
#ifndef SIFT_AGG_BYTES_H
#define SIFT_AGG_BYTES_H

#include "core/host.h"

typedef struct SiftBytes
{
	MemoryContext cx;
	uint8	   *buf;
	uint32		len;
	uint32		cap;
} SiftBytes;

static inline void
sift_bytes_init(SiftBytes *b, MemoryContext cx)
{
	memset(b, 0, sizeof(*b));
	b->cx = cx;
}

static inline void
sift_bytes_reset(SiftBytes *b)
{
	b->len = 0;
}

static inline void
sift_bytes_free(SiftBytes *b)
{
	if (b->buf != NULL)
		pfree(b->buf);
	memset(b, 0, sizeof(*b));
}

/* The room for more bytes: the pointer to write them at; a buffer of more than MaxAllocSize is a statement error */
static inline uint8 *
sift_bytes_room(SiftBytes *b, uint32 more)
{
	const uint64 need = (uint64) b->len + more;

	if (need > b->cap)
	{
		if (need > MaxAllocSize)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a key of %llu bytes is over 1 GB", (unsigned long long) need),
							errhint("Group by or count a shorter value.")));
		b->cap = (uint32) Min(Max(Max((uint64) b->cap * 2, need), 64), MaxAllocSize);
		if (b->buf == NULL)
			b->buf = MemoryContextAlloc(b->cx, b->cap);
		else
			b->buf = repalloc(b->buf, b->cap);
	}
	return b->buf + b->len;
}

static inline void
sift_bytes_put(SiftBytes *b, const void *p, uint32 n)
{
	if (n > 0)
		memcpy(sift_bytes_room(b, n), p, n);
	b->len += n;
}

static inline void
sift_bytes_put1(SiftBytes *b, uint8 c)
{
	*sift_bytes_room(b, 1) = c;
	b->len++;
}

#endif							/* SIFT_AGG_BYTES_H */
