/*
 * core/alloc_simd.h - buffers that grow or are replaced without a state an error can leave half made: the new memory is had before the old one is given up, and
 * the pointer and its capacity change together after it, so that an object kept across statements (a cached segment, a memo, a shredder) is whole after an
 * out-of-memory error in the middle of a grow. A SIMD kernel may read up to `pad` bytes past the data: those are zero.
 *
 * The grows are macros over a pointer and a capacity of any integer type; newcap is evaluated twice: pass a variable.
 */
#ifndef SIFT_CORE_ALLOC_SIMD_H
#define SIFT_CORE_ALLOC_SIMD_H

#include "core/host.h"

/* n items of width bytes: a count whose size does not fit in Size is an error, not a smaller buffer */
static inline Size
sift_alloc_bytes(Size n, Size width)
{
	if (width != 0 && n > SIZE_MAX / width)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a buffer of %zu items of %zu bytes is too large", n, width),
						errhint("Process fewer rows or narrower values at once.")));
	return n * width;
}

/* len bytes and pad zero bytes after them, aligned to align, in cx (above 1 GB too) */
static inline void *
sift_vec_alloc(MemoryContext cx, Size len, Size pad, Size align)
{
	char	   *p;

	if (pad > SIZE_MAX - len)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a buffer of %zu bytes and %zu of padding is too large", len, pad),
						errhint("Process fewer rows or narrower values at once.")));
	p = MemoryContextAllocAligned(cx, len + pad, align, MCXT_ALLOC_HUGE);

	memset(p + len, 0, pad);
	return p;
}

/* A new window of cap bytes (and pad zero bytes) in place of old, whose contents the caller refills: old is freed once the new one is had */
static inline void *
sift_window_replace(MemoryContext cx, void *old, Size cap, Size pad, Size align)
{
	void	   *p = sift_vec_alloc(cx, cap, pad, align);

	if (old != NULL)
		pfree(old);
	return p;
}

/* p (NULL: none yet) grown to bytes, its contents kept */
static inline void *
sift_regrow_to(MemoryContext cx, void *p, Size bytes)
{
	return p != NULL ? repalloc_huge(p, bytes) : MemoryContextAllocHuge(cx, bytes);
}

#define sift_window_grow_safe(cx, buf, cap, newcap, width, pad, align) \
	((buf) = sift_window_replace((cx), (buf), sift_alloc_bytes((Size) (newcap), (width)), (pad), (align)), (cap) = (newcap))

#define sift_regrow_safe(cx, p, cap, newcap, width) \
	((p) = sift_regrow_to((cx), (p), sift_alloc_bytes((Size) (newcap), (width))), (cap) = (newcap))

#endif							/* SIFT_CORE_ALLOC_SIMD_H */
