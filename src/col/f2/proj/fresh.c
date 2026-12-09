/*
 * col/f2/proj/fresh.c - link lookup for ordered projection (sift_proj) parts.
 */
#include "core/host.h"

#include "col/f2/proj/proj.h"

const SiftProjLink *
sift_proj_link_of(const SiftProjParts *p, uint64 src_gen)
{
	int			lo = 0,
				hi = p->nlinks - 1,
				first = -1;

	while (lo <= hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (p->links[mid].src_gen == src_gen)
		{
			first = mid;
			hi = mid - 1;
		}
		else if (p->links[mid].src_gen < src_gen)
			lo = mid + 1;
		else
			hi = mid - 1;
	}
	return first >= 0 ? &p->links[first] : NULL;
}
