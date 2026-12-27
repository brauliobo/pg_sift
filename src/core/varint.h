/*
 * core/varint.h - LEB128 varints and zigzag, the one codec of the byte formats (posting positions, term blocks, bitmap lists,
 * write buffer row records). Portable (C library only).
 */
#ifndef SIFT_VARINT_H
#define SIFT_VARINT_H

#include <stdint.h>

/* Writes x at p (at most 10 bytes); returns the end */
static inline uint8_t *
sift_put_varint(uint8_t *p, uint64_t x)
{
	for (; x >= 0x80; x >>= 7)
		*p++ = (uint8_t) (x | 0x80);
	*p++ = (uint8_t) x;
	return p;
}

/* Signed integers as unsigned ones that stay small near zero */
static inline uint64_t
sift_zigzag(int64_t v)
{
	return ((uint64_t) v << 1) ^ (uint64_t) (v >> 63);
}

static inline int64_t
sift_unzigzag(uint64_t z)
{
	return (int64_t) (z >> 1) ^ -(int64_t) (z & 1);
}

#endif							/* SIFT_VARINT_H */
