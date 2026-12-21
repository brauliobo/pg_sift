/*
 * col/f2/agg/preagg_elem_where.c - element WHERE predicate check on preagg group headers.
 */
#include "postgres.h"

#include "port/pg_bitutils.h"

#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/unnest/int.h"

bool
sift_agg_preagg_elem_where_passes(const SiftPreaggGroupHdr *grp, const int *cdim,
								  const SiftKeyDict *dict, const SiftVec *ev,
								  struct SiftAggElemEval *eev, uint64 eev_cols)
{
	SiftVec		ev1[SIFT_AGG_XELEM_COLS] = {0};
	SiftStrView buf1[SIFT_AGG_XELEM_COLS] = {0};
	uint64		valid1[SIFT_AGG_XELEM_COLS] = {0};
	uint64		keep[SIFT_VEC_WORDS] = {0};

	for (uint64 m = eev_cols; m != 0; m &= m - 1)
	{
		const int	c = pg_rightmost_one_pos64(m);
		const int	d = cdim[c];

		if (d < 0)
			return false;
		ev1[c] = (SiftVec) {.data = &buf1[c], .valid = &valid1[c], .len = 1, .dense = true, .type = ev[c].type};
		if (!((grp->dim_null_mask >> d) & 1))
		{
			sift_agg_preagg_dict_str_vec(&ev1[c], &dict[d], grp->keys[d], 0);
			valid1[c] = 1;
		}
	}
	sift_agg_elem_eval(eev, ev1, 0, 1, NULL, keep);
	return (keep[0] & 1) != 0;
}
