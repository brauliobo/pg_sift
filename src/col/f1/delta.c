#include "postgres.h"

#include "col/f1/pagg.h"
#include "col/f1/scan/int.h"

int
sift_col_unit_net_rows(const SiftColUnit *unit)
{
	ColUnit    *cu = unit->priv;

	if (cu->lane || unit_clean(cu) || !unit_pages_allvisible(cu))
		return -1;
	if (cu->live == NULL)
	{
		uint32		ndead;

		cu->live = MemoryContextAllocZero(cu->src->arena, SIFT_COL_NWORDS(unit->nrows) * sizeof(uint64));
		ndead = sift_cseg_live_dead(cu->seg, cu->u, cu->live);
		if (sift_cseg_net_has(cu->seg, cu->u, ndead))
			cu->net_dead = ndead;
	}
	return cu->net_dead ? (int) (unit->nrows - cu->net_dead) : -1;
}

uint32
sift_col_unit_net_dead(const SiftColUnit *unit)
{
	return ((ColUnit *) unit->priv)->net_dead;
}
