#ifndef SIFT_F2_ORDINALS_H
#define SIFT_F2_ORDINALS_H

#include "core/host.h"

/* Sorted sets of row ordinals. A short buffer returns cap + 1. */
static inline uint32
sift_excl_union_u16(const uint16 *a, uint32 na, const uint16 *b, uint32 nb, uint16 *out, uint32 cap)
{
	uint32		i = 0,
				j = 0,
				n = 0;

	while (i < na || j < nb)
	{
		uint16		v = j == nb || (i < na && a[i] <= b[j]) ? a[i] : b[j];

		if (n == cap)
			return cap + 1;
		out[n++] = v;
		i += i < na && a[i] == v;
		j += j < nb && b[j] == v;
	}
	return n;
}

#endif
