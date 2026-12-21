/*
 * agg/star/run_par.c - DSM serialization and parallel worker mapping for star-join dimensions.
 */
#include "postgres.h"

#include "access/genam.h"
#include "executor/executor.h"
#include "pgstat.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "agg/scan_src.h"
#include "agg/scope/route.h"
#include "agg/star/lazy.h"
#include "agg/star/row.h"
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

bool
sift_agg_star_try_scope_probe(SiftAggStarRun *r, int d, uint64 budget)
{
	const SiftAggXDim *xd = &r->x->dim[d];
	const Expr *kexpr = xd->scope_keys;
	const Const *c;
	int64		kbuf[64], *skeys = NULL;
	int			nkeys;
	int			src = -1;
	uint32		nm;
	int64	   *members;
	bool	   *keep;
	Relation	summary;
	bool		ok;
	StarRead	rd;
	uint32		kept = 0;

	if (!OidIsValid(xd->scope_summary_oid) || kexpr == NULL || xd->nkeys != 1 || xd->npay != 0 || r->x->on[d] != NIL)
		return false;
	if (r->fact_src == NULL || r->fact_src->index == NULL || r->fact_src->ops == NULL ||
		r->fact_src->ops->scope == NULL || r->fact_src->ops->scope->probe_members == NULL)
		return false;
	if (!ActiveSnapshotSet())
		return false;
	for (int s = 0; s < r->x->ndims; s++)
	{
		const SiftAggXDim *xs = &r->x->dim[s];

		if (s == d || !r->have[s] || r->found[s] != NULL)
			continue;
		if (!sift_star_emptied_by_dim(xs->mode) || xs->nkeys != 1 ||
			xs->fsrc[0] != xd->fsrc[0] || xs->fatt[0] != xd->fatt[0])
			continue;
		if (r->dim[s].exact == NULL || r->dim[s].nexact == 0 || r->dim[s].shape.kcls[0] != SSC_INT)
			continue;
		if (src < 0 || r->dim[s].nexact < r->dim[src].nexact)
			src = s;
	}
	if (src < 0)
		return false;
	while (kexpr != NULL && IsA(kexpr, RelabelType))
		kexpr = ((const RelabelType *) kexpr)->arg;
	if (kexpr == NULL || !IsA(kexpr, Const) || ((const Const *) kexpr)->constisnull)
		return false;
	c = (const Const *) kexpr;
	nkeys = sift_agg_route_keys(c->consttype, c->constvalue, kbuf, lengthof(kbuf), &skeys);
	if (nkeys <= 0)
		return false;
	nm = r->dim[src].nexact;
	members = palloc_array(int64, nm);
	keep = palloc0_array(bool, nm);
	for (uint32 i = 0; i < nm; i++)
		members[i] = r->dim[src].exact[i];
	summary = try_index_open(xd->scope_summary_oid, AccessShareLock);
	if (summary == NULL)
	{
		pfree(keep);
		pfree(members);
		if (skeys != kbuf)
			pfree(skeys);
		return false;
	}
	ok = r->fact_src->ops->scope->probe_members(r->fact_src->index, summary, xd->scope_ord,
												GetActiveSnapshot(), skeys, nkeys, members, (int) nm, keep);
	if (ok)
		pgstat_count_index_scan(summary);
	index_close(summary, NoLock);
	if (skeys != kbuf)
		pfree(skeys);
	if (!ok)
	{
		pfree(keep);
		pfree(members);
		return false;
	}
	sift_star_read_of(r->x, d, budget, &rd);
	sift_star_dim_init(&r->dim[d], &rd.shape);
	for (uint32 i = 0; i < nm; i++)
	{
		SiftStarRow row = {0};

		if (!keep[i])
			continue;
		row.key_i[0] = members[i];
		sift_star_dim_add_key(&r->dim[d], &row);
		kept++;
	}
	pfree(keep);
	pfree(members);
	sift_star_dim_finish(&r->dim[d]);
	r->dim[d].nnull = 0;
	r->any_row[d] = (kept > 0);
	r->have[d] = true;
	r->dirty[d] = false;
	return true;
}
