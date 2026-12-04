/*
 * col/f2/sink/ext_nan.c - the NaN cells of a numeric column of a slice of the pull (SiftF2PullCol.nan): a null cell the granule, the slab, a column delta or the store of a sift_table tags
 * SIFT_COLTAG_UNSURE is the NaN of the column, which the vector of the column marks (SiftVec.nan) for the consumer to fold or refuse.
 */
#include "postgres.h"

#include "col/f2/sink/ext_int.h"

void
sift_f2_pull_nan_reset(SiftF2Pull *p, int i)
{
	p->vec[i].nan = NULL;
	if (p->nan[i] != NULL)
		memset(p->nan[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
}

void
sift_f2_pull_put_nan(SiftF2Pull *p, int i, uint32 j, bool isnull, uint8 tag)
{
	const uint64 bit = UINT64CONST(1) << (j & 63);

	if (p->nan[i] == NULL)
		return;
	if (isnull && tag == SIFT_COLTAG_UNSURE)
	{
		p->nan[i][j >> 6] |= bit;
		p->vec[i].nan = p->nan[i];
	}
	else
		p->nan[i][j >> 6] &= ~bit;
}
