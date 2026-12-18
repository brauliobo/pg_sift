/*
 * agg/star/run_par.c - DSM serialization and parallel worker mapping for star-join dimensions.
 */
#include "postgres.h"

#include "executor/executor.h"
#include "utils/memutils.h"

#include "agg/star/lazy.h"
#include "agg/star/run_int.h"

/* The tables as one block: the offset of each from the start and whether the found flags answer it, then each table flat (agg/star/flat.c), or the answer of the flags (agg/join/found.h) */
static uint64
dim_flat_bytes(const SiftAggStarRun *r, int d)
{
	if (r->found[d] != NULL)
		return sift_agg_found_flat_bytes(r->found[d]);
	return r->dim[d].lazy != NULL ? 0 : sift_star_dim_flat_bytes(&r->dim[d]);
}

uint64
sift_agg_star_flat_bytes(const SiftAggStarRun *r)
{
	uint64		bytes = MAXALIGN(2 * r->x->ndims * sizeof(uint64));

	for (int d = 0; d < r->x->ndims; d++)
		bytes += dim_flat_bytes(r, d);
	return bytes;
}

uint64
sift_agg_star_flat_write(const SiftAggStarRun *r, char *dst)
{
	uint64	   *off = (uint64 *) dst;
	uint64		at = MAXALIGN(2 * r->x->ndims * sizeof(uint64)),
				rows = 0;

	for (int d = 0; d < r->x->ndims; d++)
	{
		off[2 * d] = at;
		if (r->found[d] != NULL)
		{
			off[2 * d + 1] = 1;
			sift_agg_found_flat_write(r->found[d], dst + at);
		}
		else if (r->dim[d].lazy != NULL)
			off[2 * d + 1] = 2;
		else
		{
			off[2 * d + 1] = 0;
			sift_star_dim_flat_write(&r->dim[d], dst + at);
			rows += r->dim[d].nrows;
		}
		at += dim_flat_bytes(r, d);
	}
	return rows;
}

void
sift_agg_star_map(SiftAggStarRun *r, const char *src)
{
	const uint64 *off = (const uint64 *) src;

	for (int d = 0; d < r->x->ndims; d++)
	{
		const uint64 tag = off[2 * d + 1];

		if (tag == 2)
		{
			if (!(r->have[d] && r->dim[d].lazy != NULL))
			{
				bool		ok;

				sift_agg_star_free_dim(r, d);
				if (r->ps[d] == NULL && r->css != NULL)
				{
					MemoryContext old = MemoryContextSwitchTo(r->qcx);
					Plan	   *p = list_nth(((CustomScan *) r->css->ss.ps.plan)->custom_plans, d);

					r->ps[d] = ExecInitNode(p, r->css->ss.ps.state, 0);
					r->css->custom_ps = lappend(r->css->custom_ps, r->ps[d]);
					MemoryContextSwitchTo(old);
				}
				ok = sift_star_lazy_try(r->ps[d], r->x, d, sift_agg_star_dim_budget(r, d), 0, r->fact_src, r->cx, &r->dim[d]);
				SIFT_INVARIANT(ok, "parallel lazy lookup initialization failed");
			}
			r->found[d] = NULL;
			r->have[d] = true;
			r->shared[d] = false;
		}
		else
		{
			sift_agg_star_free_dim(r, d);
			r->found[d] = tag == 1 ? sift_agg_found_flat_map(src + off[2 * d], r->cx) : NULL;
			if (r->found[d] == NULL)
				sift_star_dim_flat_map(&r->dim[d], src + off[2 * d]);
			r->have[d] = r->shared[d] = r->found[d] == NULL;
		}
		r->part[d] = r->chunk[d] = 0;
		r->nparts[d] = 1;
		r->chunk_more[d] = r->keyed[d] = r->in_keys[d] = r->dirty[d] = r->any_row[d] = false;
	}
	r->passes = 1;
	sift_agg_star_update_pair_empty(r);
}
