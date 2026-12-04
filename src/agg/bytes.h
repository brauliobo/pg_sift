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

typedef struct SiftHugeBytes
{
	MemoryContext cx;
	uint8	   *buf;
	Size		len;
	Size		cap;
} SiftHugeBytes;

static inline void
sift_hbytes_init(SiftHugeBytes *b, MemoryContext cx)
{
	memset(b, 0, sizeof(*b));
	b->cx = cx;
}

static inline void
sift_hbytes_reset(SiftHugeBytes *b)
{
	b->len = 0;
}

static inline void
sift_hbytes_free(SiftHugeBytes *b)
{
	if (b->buf != NULL)
		pfree(b->buf);
	memset(b, 0, sizeof(*b));
}

static inline const uint8 *
sift_hbytes_data(const SiftHugeBytes *b)
{
	return b->buf != NULL ? b->buf : (const uint8 *) "";
}

static inline uint8 *
sift_hbytes_room(SiftHugeBytes *b, Size more)
{
	const Size	need = b->len + more;

	if (need < b->len)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("byte buffer size overflow"),
						errhint("Use shorter or fewer key and value columns.")));
	if (need > b->cap)
	{
		Size		ncap = b->cap >= 1024 ? b->cap : 1024;

		while (ncap < need)
			ncap = ncap <= SIZE_MAX / 2 ? ncap * 2 : need;
		b->cap = ncap;
		if (b->buf == NULL)
			b->buf = MemoryContextAllocExtended(b->cx, b->cap, MCXT_ALLOC_HUGE);
		else
			b->buf = repalloc_extended(b->buf, b->cap, MCXT_ALLOC_HUGE);
	}
	return b->buf != NULL ? b->buf + b->len : NULL;
}

static inline void
sift_hbytes_put(SiftHugeBytes *b, const void *p, Size n)
{
	if (n > 0)
		memcpy(sift_hbytes_room(b, n), p, n);
	b->len += n;
}

/* the next bytes start MAXALIGNed: a by-reference Datum read in place */
static inline void
sift_hbytes_align(SiftHugeBytes *b)
{
	const Size	pad = MAXALIGN(b->len) - b->len;

	if (pad > 0)
		memset(sift_hbytes_room(b, pad), 0, pad);
	b->len += pad;
}

static inline void
sift_hbytes_put1(SiftHugeBytes *b, uint8 c)
{
	*sift_hbytes_room(b, 1) = c;
	b->len++;
}

#endif							/* SIFT_AGG_BYTES_H */
