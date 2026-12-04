#ifndef SIFT_CORE_EXTENT_H
#define SIFT_CORE_EXTENT_H

#include "core/host.h"

typedef struct SiftExtent
{
	BlockNumber start;
	uint32		nblocks;
} SiftExtent;

/* A list of extents that grows as it is added to */
typedef struct SiftExtVec
{
	SiftExtent *ext;
	int			n;
	int			cap;
} SiftExtVec;

extern void sift_ext_vec_add(SiftExtVec *v, const SiftExtent *e);

/* The nsrc extents of src moved to the end of *ext (of *n, NULL when none, its capacity the power of two above): nothing when nsrc is 0 */
extern void sift_ext_append(SiftExtent **ext, int *n, const SiftExtent *src, int nsrc);

/* The extents of v moved to the end of *ext (of *n, its capacity the power of two above): the list a manifest edit releases */
extern void sift_ext_vec_drain(SiftExtVec *v, SiftExtent **ext, int *n);

#endif
