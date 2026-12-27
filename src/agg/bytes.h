/*
 * agg/bytes.h - a growing byte buffer, the form the keys of agg/distinct/ffi.h (the columns of a COUNT(DISTINCT) row) and of agg/argext/argext.h (the columns of an ORDER BY) are built in.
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
sift_hbytes_free(SiftHugeBytes *b)
{
	if (b->buf != NULL)
		pfree(b->buf);
	memset(b, 0, sizeof(*b));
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
