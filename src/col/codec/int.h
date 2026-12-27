/*
 * col/codec/int.h - what the tests and kernel harnesses of the codec read besides col/codec/codec.h: the vertical bit-packing layout and the scalar table.
 */
#ifndef SIFT_COLCODEC_INT_H
#define SIFT_COLCODEC_INT_H

#include "col/codec/codec.h"
#include "core/par/arena.h"
#include "core/par/sbuf.h"

static inline uint32
get32(const uint8 *p)
{
	uint32		x;

	memcpy(&x, p, 4);
	return x;
}

static inline void
clear_tail(uint64 *bits, uint32 n)
{
	if (n % 64)
		bits[n / 64] &= (UINT64CONST(1) << (n % 64)) - 1;
}

#endif							/* SIFT_COLCODEC_INT_H */
