/*
 * col/f2/cube/evict_l1.c - buffers incoming level-1 rows for a summary build key and materializes them at the fold threshold.
 */
#include "core/host.h"
#include "col/f2/cube/build_int.h"

void
sift_sbld_l1_push_rows(SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows,
					   const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map)
{
	const SiftScopeShape sh = b->spec.shape;
	const bool	ht = b->spec.time_leaf >= 0;
	uint32		skip_mask = 0;
	uint16		dim_mask = 0;

	if (k->l1_rows.data == NULL)
		initStringInfo(&k->l1_rows);
	for (uint32 m = 0; m < sh.nmeas; m++)
	{
		if (rows->meas[m] == NULL)
			skip_mask |= UINT32_C(1) << m;
		else if (rows->meas_null[m] != NULL)
			for (uint32 ri = 0; ri < nsel; ri++)
				if (rows->meas_null[m][sel[ri]] == SIFT_MEAS_ASIDE)
				{
					skip_mask |= UINT32_C(1) << m;
					break;
				}
	}
	for (uint32 d = 0; d < sh.ndims; d++)
		if (rows->dim[d] != NULL)
			dim_mask |= (uint16) (1U << d);
	for (uint32 ri = 0; ri < nsel; ri++)
	{
		const uint32 r = sel[ri];
		const bool	has_t = rows->time != NULL && (rows->time_null == NULL || !rows->time_null[r]);
		uint32		valid_mask = 0;
		uint16		dset_flags = 0;
		int64		dset_val[SIFT_SCOPE_DSETS_CAP];
		uint32		hdr[3];

		for (uint32 m = 0; m < sh.nmeas; m++)
			if (!(skip_mask & (UINT32_C(1) << m)) && rows->meas[m] != NULL && (rows->meas_null[m] == NULL || !rows->meas_null[m][r]))
				valid_mask |= UINT32_C(1) << m;
		for (uint32 d = 0; d < sh.ndsets; d++)
		{
			if (rows->dset[d] != NULL && (rows->dset_null[d] == NULL || !rows->dset_null[d][r]))
			{
				dset_flags |= (uint16) (1U << (1 + d));
				dset_val[d] = rows->dset[d][r];
			}
			else if (d == 0 && rows->dset[0] == NULL && rows->member != NULL && (rows->member_null == NULL || !rows->member_null[r]))
			{
				dset_flags |= (uint16) (1U << 1);
				dset_val[0] = rows->member[r];
			}
			else if (d == 1 && rows->dset[1] == NULL && rows->dset_filter_meas_p1 > 0 &&
					 rows->member != NULL && (rows->member_null == NULL || !rows->member_null[r]))
			{
				const uint32 fm = (uint32) (rows->dset_filter_meas_p1 - 1);

				if (fm < sh.nmeas && !(skip_mask & (UINT32_C(1) << fm)) && (valid_mask & (UINT32_C(1) << fm)))
				{
					dset_flags |= (uint16) (1U << 2);
					dset_val[1] = rows->member[r];
				}
			}
		}
		hdr[0] = valid_mask;
		hdr[1] = skip_mask;
		hdr[2] = (uint32) dim_mask | (((uint32) ((has_t ? 1U : 0U) | dset_flags)) << 16);
		appendBinaryStringInfo(&k->l1_rows, (const char *) hdr, sizeof(hdr));
		if (has_t)
		{
			int64		t = rows->time[r];

			appendBinaryStringInfo(&k->l1_rows, (const char *) &t, sizeof(t));
			if (ht)
				sift_mmap_add(&k->mmap, sift_scope_month_of(t), k->narrivals);
		}
		for (uint32 d = 0; d < sh.ndims; d++)
			if (dim_mask & (1U << d))
			{
				int64		v = rows->dim[d][r];

				if (map != NULL && map->map[d] != NULL && v >= 0)
				{
					SIFT_INVARIANT((uint64) v < map->nmap[d],
								   "scope cube: dictionary code %lld outside its part dictionary", (long long) v);
					v = map->map[d][v];
				}
				wire_put_var(&k->l1_rows, wire_zig(v));
			}
		for (uint32 m = 0; m < sh.nmeas; m++)
			if (valid_mask & (UINT32_C(1) << m))
				appendBinaryStringInfo(&k->l1_rows, (const char *) &rows->meas[m][r], sizeof(int64));
		for (uint32 d = 0; d < sh.ndsets; d++)
			if (dset_flags & (1U << (1 + d)))
				wire_put_var(&k->l1_rows, wire_zig(dset_val[d]));
	}
	{
		const Size	def_fold = k->nrefs + 1 < SIFT_SCOPE_L1_MIN ? SIFT_L1_ROWBUF_FOLD_SMALL : SIFT_L1_ROWBUF_FOLD;
		const Size	per_key = b->budget / (Size) Max(b->nactive, 1U);
		const Size	fold_at = (b->budget < 2 * SIFT_L1_ROWBUF_FOLD_SMALL && per_key >= SIFT_L1_ROWBUF_KEEP)
			? Min(def_fold, Max((Size) BLCKSZ, per_key / 8))
			: def_fold;

		if ((Size) k->l1_rows.len >= fold_at)
			sift_sbld_l1_materialize(b, k);
	}
}
