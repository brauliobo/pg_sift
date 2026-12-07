/*
 * col/f2/cube/dset_filter.c - filtered distinct-id set (dset[1]) helpers for scope cubes.
 * Populates dset[1] with member_id only on rows where the primary bucketed map measure is non-NULL.
 * Portable (core/host.h only).
 */
#include "core/host.h"

#include "col/f2/cube/int.h"

int
sift_dset_filter_pick(const SiftScopeMapMeasures *maps, const SiftScopeListMeasures *lists)
{
	if (maps != NULL)
		for (int i = 0; i < maps->n; i++)
			if (maps->entry[i].has_bins)
				return maps->entry[i].slot;
	if (lists != NULL)
		for (int i = 0; i < lists->n; i++)
			if (lists->entry[i].has_bins)
				return lists->entry[i].avg_slot;
	return -1;
}

void
sift_dset_filter_cube_row(SiftScopeCubeAcc *a, const SiftScopeRows *r, uint32 row)
{
	const SiftScopeShape s = a->shape;

	for (uint32 d = 0; d < s.ndsets; d++)
	{
		if (r->dset_ovf_mask & (1U << d))
			sift_scube_dset_append(a, d, NULL, 1);
		else if (r->dset[d] != NULL && (r->dset_null[d] == NULL || !r->dset_null[d][row]))
			sift_scube_dset_append(a, d, &r->dset[d][row], 1);
		else if (d == 0 && r->dset[0] == NULL && r->member != NULL &&
				 (r->member_null == NULL || !r->member_null[row]))
		{
			const uint32 id = (uint32) r->member[row];

			sift_scube_dset_append(a, 0, (uint64) r->member[row] <= UINT32_MAX ? &id : NULL, 1);
		}
		else if (d == 1 && r->dset[1] == NULL && r->dset_filter_meas_p1 > 0 &&
				 r->member != NULL && (r->member_null == NULL || !r->member_null[row]))
		{
			const uint32 fm = (uint32) (r->dset_filter_meas_p1 - 1);

			if (fm < s.nmeas && r->meas[fm] != NULL &&
				(r->meas_null[fm] == NULL || r->meas_null[fm][row] == 0))
			{
				const uint32 id = (uint32) r->member[row];

				sift_scube_dset_append(a, 1, (uint64) r->member[row] <= UINT32_MAX ? &id : NULL, 1);
			}
		}
	}
}
