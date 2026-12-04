/*
 * core/slice.h - a slice of bytes (a pointer and a length, no terminator) as the C string a library function needs: strtod, strtof and their kind read
 * until a byte that ends a number, which a slice of a larger buffer may not have before its end. The copy is on the stack up to 255 bytes.
 */
#ifndef SIFT_CORE_SLICE_H
#define SIFT_CORE_SLICE_H

#include "core/host.h"

typedef struct SiftCStrBuf
{
	char	   *s;
	char		stack[256];
} SiftCStrBuf;

/* p[0..len) and a '\0' after it, in b */
static inline const char *
sift_cstr_of(SiftCStrBuf *b, const char *p, Size len)
{
	if (len >= MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a string of %zu bytes is too large", len),
						errhint("Store values shorter than 1 GB.")));
	b->s = len < sizeof(b->stack) ? b->stack : palloc(len + 1);
	if (len > 0)
		memcpy(b->s, p, len);
	b->s[len] = '\0';
	return b->s;
}

static inline void
sift_cstr_done(SiftCStrBuf *b)
{
	if (b->s != b->stack)
		pfree(b->s);
}

#endif							/* SIFT_CORE_SLICE_H */
