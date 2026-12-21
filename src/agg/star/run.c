/*
 * agg/star/run.c - the dimensions of a star join read from the plans of the node (agg/star/run.h).
 */
/* check-memory: allow-allocs every array here follows the dimensions of one statement, not the rows of the table */
#include "postgres.h"

#include "miscadmin.h"
#include "access/genam.h"
#include "catalog/pg_type_d.h"
#include "executor/nodeHash.h"
#include "nodes/extensible.h"
#include "pgstat.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rangetypes.h"
#include "utils/snapmgr.h"
#include "utils/typcache.h"

#include "agg/budget.h"
#include "agg/datum.h"
#include "agg/dim_cache.h"
#include "agg/join/lookup.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/scope/route.h"
#include "agg/star/first_row.h"
#include "agg/star/intersect.h"
#include "agg/star/keys.h"
#include "agg/star/lazy.h"
#include "agg/star/leaves.h"
#include "agg/star/row.h"
#include "agg/star/radix.h"
#include "agg/star/run_int.h"
#include "agg/star/cost.h"
#include "agg/star/dense.h"
#include "core/limits.h"

uint64
sift_agg_star_budget(int ndims)
{
	return Min(Max((uint64) get_hash_memory_limit() / 2 / Max(ndims, 1), 4096), MaxAllocSize);
}

static uint64
dim_min_hash_bytes(const SiftAggStarRun *r, int d)
{
	SiftStarShape sh;

	sift_star_shape_of(r->x, d, 0, &sh);
	return sift_star_min_hash_bytes(&sh);
}

/* Remaining budget for dim d after resident dims, 2x 1-row reserve per unbuilt dim, and shared exec_budget. */
static uint64
dim_budget(const SiftAggStarRun *r, int d)
{
	const uint64 lim = Min(r->budget, sift_agg_budget_room(r->exec_budget, r->tracked_dim));
	uint64		resident = 0,
				used = 0,
				avail;
	int			unbuilt = 1;

	for (int e = 0; e < r->x->ndims; e++)
		if (e != d)
		{
			if (r->have[e])
				resident += r->dim[e].bytes;
			else if (r->found[e] == NULL)
			{
				used += Max(4096, 2 * dim_min_hash_bytes(r, e));
				unbuilt++;
			}
		}
	used += resident;
	avail = lim > used ? Max(lim - used, 4096) : 4096;
	if (unbuilt > 1)
	{
		SiftStarShape sh;

		sift_star_shape_of(r->x, d, 0, &sh);
		if (sift_star_dense_shape(&sh))
		{
			const uint64 share = lim > resident ? Max((lim - resident) / unbuilt, 4096) : 4096;

			avail = Min(avail, share);
		}
	}
	return Min(avail, MaxAllocSize);
}

SiftAggStarRun *
sift_agg_star_begin(const SiftAggExt *x, PlanState *const *children, CustomScanState *css, SiftAggFirstRow *first, MemoryContext cx)
{
	SiftAggStarRun *r = MemoryContextAllocZero(cx, sizeof(SiftAggStarRun));

	r->x = x;
	r->css = css;
	r->deferred = -1;
	r->pair_empty = false;
	r->first = first;
	r->qcx = cx;
	r->cx = sift_mem_allocset_create(cx, "sift agg star dimensions");
	r->rowcx = sift_mem_allocset_create(cx, "sift agg star row");
	sift_mem_init(&r->mt, "agg_lookup", r->cx, false, SIFT_BUDGET_HASH_MEM, 1, 2);
	r->budget = Max((uint64) get_hash_memory_limit() / 2, (uint64) 4096 * Max(x->ndims, 1));
	r->passes = 1;
	for (int d = 0; d < x->ndims; d++)
	{
		r->ps[d] = children[d];
		r->leaves[d] = !sift_star_dim_has_row_ref(&x->dim[d]) && children[d] != NULL ? sift_agg_dim_leaves(children[d], cx) : NULL;
		r->nparts[d] = 1;
		SIFT_INVARIANT(!sift_star_preserves_dim(x->dim[d].mode) || d == x->ndims - 1, "the RIGHT or FULL dimension %d of a star join of %d is its last (preserved_ok)", d, x->ndims);
	}
	return r;
}

static TupleTableSlot *
next_row(SiftAggStarRun *r, int d)
{
	MemoryContext old = MemoryContextSwitchTo(r->qcx);
	TupleTableSlot *slot = r->keyed_read != NULL ? sift_dimcache_keyed_next(r->keyed_read) :
		r->leaves[d] != NULL ? sift_agg_dim_leaves_next(r->leaves[d]) : ExecProcNode(r->ps[d]);

	MemoryContextSwitchTo(old);
	return slot;
}

static void
rewind_dim(SiftAggStarRun *r, int d)
{
	if (r->read[d] && r->leaves[d] != NULL)
		sift_agg_dim_leaves_close(r->leaves[d]);
	else if (r->read[d])
	{
		MemoryContext old = MemoryContextSwitchTo(r->qcx);

		ExecReScan(r->ps[d]);
		MemoryContextSwitchTo(old);
	}
	r->read[d] = true;
	r->any_row[d] = false;
	r->nulls[d] = 0;
}

/*
 * How the table of the pass joins: as the statement says, but a keyed dimension joins the rows of each chunk as an inner join (a right one when it keeps its own rows), and its keys, in the last pass,
 * as a semi join (semi) or an anti join (left, full, anti: the fact rows of a key no row of the part has, which an outer join keeps with a NULL dimension side)
 */
static SiftAggJoinMode
pass_mode(const SiftAggStarRun *r, int d)
{
	const SiftAggJoinMode mode = r->x->dim[d].mode;

	if (!r->keyed[d])
		return mode;
	if (r->in_keys[d])
		return mode == SAGG_J_SEMI_EQUI ? SAGG_J_SEMI_EQUI : SAGG_J_ANTI_EQUI;
	return sift_star_preserves_dim(mode) ? SAGG_J_RIGHT_EQUI : SAGG_J_INNER_EQUI;
}

static void
free_dim(SiftAggStarRun *r, int d)
{
	if (r->have[d] && !r->kept[d] && !r->shared[d])
		sift_star_dim_free(&r->dim[d]);
	r->have[d] = r->kept[d] = r->shared[d] = false;
}

/* The table of dimension d as a statement before it kept it, when the table it was read from is still the one */
static bool
find_kept(SiftAggStarRun *r, int d, uint64 budget)
{
	SiftStarShape sh;

	sift_star_shape_of(r->x, d, budget, &sh);
	r->dc[d] = sift_dimcache_try(r->ps[d], &r->x->dim[d], &sh, r->cx);
	if (r->dc[d] == NULL || !sift_dimcache_find(r->dc[d], budget, &r->dim[d]))
	{
		if (!sift_dimcache_stamped(r->dc[d]))
			r->dc[d] = NULL;
		return false;
	}
	r->any_row[d] = (r->dim[d].nrows > 0 || r->dim[d].nnull > 0);
	r->have[d] = r->kept[d] = true;
	r->hits++;
	return true;
}

static uint32
guard_mask(const SiftAggStarRun *r, bool any_row_only)
{
	uint32		mask = 0;

	for (int d = 0; d < r->x->ndims; d++)
		mask |= any_row_only ? r->x->dim[d].guard_any_row : r->x->dim[d].guard_dims;
	return mask;
}

static bool
guards_ok(const SiftAggStarRun *r, int d)
{
	const uint32 guards = r->x->dim[d].guard_dims;
	const uint32 any_row = r->x->dim[d].guard_any_row;

	for (int g = 0; g < r->x->ndims; g++)
	{
		if ((guards & (UINT32_C(1) << g)) == 0)
			continue;
		if (r->dim[g].nrows == 0 && ((any_row & (UINT32_C(1) << g)) == 0 || !r->any_row[g]))
			return false;
	}
	return true;
}

static void
skip_dim(SiftAggStarRun *r, int d)
{
	MemoryContext old = MemoryContextSwitchTo(r->cx);
	SiftStarShape sh;

	free_dim(r, d);
	r->dc[d] = NULL;
	r->found[d] = NULL;
	sift_star_shape_of(r->x, d, dim_budget(r, d), &sh);
	sift_star_dim_init(&r->dim[d], &sh);
	sift_star_dim_finish(&r->dim[d]);
	r->have[d] = true;
	r->dirty[d] = true;
	MemoryContextSwitchTo(old);
}

/* Load current partition (or next chunk / distinct-keys pass) from radix spill set without any ExecReScan */
static void
load_from_radix(SiftAggStarRun *r, int d, uint64 budget, uint32 pass)
{
	SiftStarRadix *rx = r->radix[d];
	StarRead	rd;
	bool		fits;

	sift_star_read_of(r->x, d, budget, &rd);
	if (r->chunk[d] > 0 || r->in_keys[d])
	{
		rd.shape.mode = pass_mode(r, d);
		fits = sift_star_radix_load(rx, r->part[d], &rd.shape, &r->dim[d], !r->in_keys[d], r->in_keys[d],
									r->in_keys[d], &r->chunk_more[d]);
		if (!fits)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("the keys of a dimension of a star join do not fit work_mem"),
							errhint("Increase work_mem.")));
		return;
	}
	rd.shape.mode = r->x->dim[d].mode;
	fits = sift_star_radix_fit(rx, r->part[d], &rd.shape, &r->dim[d], (uint32) sift_limit(star_join_parts, STAR_MAX_PARTS), r->part[d] == 0 && pass == 0, &r->nparts[d], &r->chunk_more[d]);
	if (fits)
		return;

	/* Partition still exceeds budget (skew or single-part range join): stream chunks from local spill file */
	{
		const SiftAggJoinMode mode = r->x->dim[d].mode;

		sift_star_dim_free(&r->dim[d]);
		if (!sift_star_chunks(mode, r->x->on[d] != NIL))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("a dimension of a star join does not fit work_mem and no chunks of it answer the join"),
							errdetail("A range semi or anti join, or an outer, semi or anti join with a condition on its pairs, is not read in chunks."),
							errhint("Increase work_mem.")));
		r->keyed[d] = mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_ANTI_EQUI || sift_star_keeps_fact(mode);
		r->chunk[d] = 0;
		r->in_keys[d] = mode == SAGG_J_SEMI_EQUI || mode == SAGG_J_ANTI_EQUI;
		rd.shape.mode = pass_mode(r, d);
		fits = sift_star_radix_load(rx, r->part[d], &rd.shape, &r->dim[d], !r->in_keys[d], true,
									r->in_keys[d], &r->chunk_more[d]);
		if (!fits)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("the keys of a dimension of a star join do not fit work_mem"),
							errhint("Increase work_mem.")));
	}
}

/*
 * Single-pass dimension build: reads child PlanState r->ps[d] strictly ONCE.
 * If the dimension fits in budget, builds directly into r->dim[d] (supporting dim_cache & shared_dim).
 * On first overflow, spills buffered + remaining rows into radix partitions (agg/star/radix.h) in that
 * same pass and loads part 0 from local BufFile (zero ExecReScan calls!).
 */
static void
close_keyed_read(SiftAggStarRun *r)
{
	if (r->keyed_read != NULL)
		sift_dimcache_keyed_close(r->keyed_read);
	r->keyed_read = NULL;
}

static bool
try_scope_probe(SiftAggStarRun *r, int d, uint64 budget)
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

static void
build_dim(SiftAggStarRun *r, int d, uint32 pass)
{
	MemoryContext old = MemoryContextSwitchTo(r->cx);
	MemoryContext dim_cx;
	const uint64 budget = dim_budget(r, d);
	const bool	preserves = sift_star_preserves_dim(r->x->dim[d].mode);
	StarRead	rd;
	SiftStarShape sh;
	SiftAggSharedDim *share = NULL;
	bool		keep = false;
	bool		hit = false;
	bool		spilled = false;
	TupleTableSlot *slot;

	free_dim(r, d);
	r->dc[d] = NULL;
	if (pass == 0)
	{
		sift_star_radix_free(r->radix[d]);
		r->radix[d] = NULL;
	}

	if (pass == 0 && (guard_mask(r, false) & (UINT32_C(1) << d)) == 0 && try_scope_probe(r, d, budget))
	{
		MemoryContextSwitchTo(old);
		return;
	}
	if (pass == 0 && r->fact.ops != NULL && !(r->x->ntests > 0 && !r->x->quals_first) &&
		(guard_mask(r, false) & (UINT32_C(1) << d)) == 0)
		r->found[d] = sift_agg_found_open(&r->fact, r->x, d, r->ps[d], r->cx, &r->fstats);
	if (r->found[d] != NULL)
	{
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}
	/* Already radix-partitioned on pass 0: load next partition / chunk from BufFile (zero ExecReScan!) */
	if (r->radix[d] != NULL && r->radix[d]->parts != NULL)
	{
		load_from_radix(r, d, budget, pass);
		r->dim[d].nnull = r->nulls[d];
		r->any_row[d] = true;
		r->have[d] = true;
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}
	if (pass == 0 && r->leaves[d] == NULL)
		r->keyed_read = sift_dimcache_keyed_open(r->ps[d], r->qcx);
	if (pass == 0 && r->keyed_read == NULL && (guard_mask(r, true) & (UINT32_C(1) << d)) == 0 &&
		sift_star_lazy_try(r->ps[d], r->x, d, budget, r->unfiltered_fact_rows, r->fact_src, r->cx, &r->dim[d]))
	{
		if (sift_star_lazy_shared_hit(r->dim[d].lazy))
			r->nshared++;
		r->have[d] = true;
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}
	if (pass == 0 && find_kept(r, d, budget))
	{
		close_keyed_read(r);
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}

	keep = (pass == 0 && r->dc[d] != NULL);
	if (pass == 0 && (guard_mask(r, true) & (UINT32_C(1) << d)) == 0)
	{
		sift_star_shape_of(r->x, d, budget, &sh);
		share = sift_agg_shared_dim_open(r->ps[d], &r->x->dim[d], &sh, &r->dim[d], &hit);
		if (keep && !hit && share != NULL)
		{
			sift_agg_shared_dim_abort(share);
			share = NULL;
		}
	}
	if (hit)
	{
		close_keyed_read(r);
		r->shared[d] = true;
		r->nshared++;
		r->have[d] = true;
		r->dirty[d] = false;
		MemoryContextSwitchTo(old);
		return;
	}

	rewind_dim(r, d);
	if (r->leaves[d] == NULL && r->keyed_read == NULL)
		r->keyed_read = sift_dimcache_keyed_open(r->ps[d], r->qcx);
	sift_star_read_of(r->x, d, budget, &rd);
	dim_cx = keep ? sift_dimcache_read_cx(r->dc[d]) : (share != NULL ? sift_agg_shared_dim_cx(share) : r->cx);
	MemoryContextSwitchTo(dim_cx);
	sift_star_dim_init(&r->dim[d], &rd.shape);

	/* Single pass over the dimension PlanState */
	const bool	dedup_keys = sift_star_filters(rd.shape.mode) && !rd.shape.on && !sift_star_period(rd.shape.mode) && rd.shape.npay == 0;

	while ((slot = next_row(r, d)) != NULL && !TupIsNull(slot))
	{
		MemoryContext save_cx;
		SiftStarRow row = {0};
		bool		anynull;

		r->any_row[d] = true;

		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(r->rowcx);
		save_cx = MemoryContextSwitchTo(r->rowcx);
		anynull = sift_star_take_row(r->x, d, &rd, slot, preserves, &row);
		MemoryContextSwitchTo(save_cx);

		if (anynull)
		{
			r->nulls[d]++;
			if (preserves)
			{
				MemoryContext cur = MemoryContextSwitchTo(r->cx);

				if (r->radix[d] == NULL)
					r->radix[d] = sift_star_radix_new(r->cx);
				sift_star_radix_put(r->radix[d], &rd.shape, &row, true);
				MemoryContextSwitchTo(cur);
			}
			continue;
		}
		if (spilled)
		{
			sift_star_radix_put(r->radix[d], &rd.shape, &row, false);
			continue;
		}
		if (!(dedup_keys ? sift_star_dim_add_key(&r->dim[d], &row) : sift_star_dim_add(&r->dim[d], &row)))
		{
			uint32		nparts = 1;

			/* Switch to single-pass radix spill without ever rescanning r->ps[d] */
			MemoryContextSwitchTo(r->cx);
			if (sift_star_parts_split(&rd.shape) && sift_star_dim_splits(&r->dim[d], 2))
			{
				const double est_rows = Max(r->ps[d]->plan->plan_rows, (double) r->dim[d].nrows);
				const double avg_str = r->dim[d].nrows > 0
					? (double) r->dim[d].bytes / (double) r->dim[d].nrows
					: (double) Max(r->ps[d]->plan->plan_width, 0);
				uint32		n = 2;

				while (n < (uint32) sift_limit(star_join_parts, STAR_MAX_PARTS) &&
					   sift_star_table_est(&rd.shape, est_rows / n, avg_str) > (double) budget)
					n <<= 1;
				nparts = n;
			}
			if (r->radix[d] == NULL)
				r->radix[d] = sift_star_radix_new(r->cx);
			sift_star_radix_spill_dim(r->radix[d], &r->dim[d], nparts);
			sift_star_dim_free(&r->dim[d]);
			if (share != NULL)
			{
				sift_agg_shared_dim_abort(share);
				share = NULL;
			}
			keep = false;
			sift_star_radix_put(r->radix[d], &rd.shape, &row, false);
			r->nparts[d] = nparts;
			r->part[d] = 0;
			spilled = true;
		}
		else if (dedup_keys && rd.shape.nkeys == 0)
			break;
	}

	close_keyed_read(r);
	MemoryContextSwitchTo(r->cx);
	if (spilled)
		load_from_radix(r, d, budget, pass);
	else
	{
		MemoryContextSwitchTo(dim_cx);
		sift_star_dim_finish(&r->dim[d]);
		r->dim[d].nnull = r->nulls[d];
		MemoryContextSwitchTo(r->cx);
		if (keep)
		{
			r->built++;
			r->kept[d] = sift_dimcache_keep(r->dc[d], &r->dim[d]);
		}
		else if (share != NULL)
		{
			sift_agg_shared_dim_publish(share, &r->dim[d]);
			r->shared[d] = true;
		}
	}
	r->dim[d].nnull = r->nulls[d];
	r->have[d] = true;
	r->dirty[d] = false;
	MemoryContextSwitchTo(old);
}

/* The pass sends the rows of a NULL key of preserved dimension d once the last row chunk of part 0 reached EOF */
static bool
streams_nulls(const SiftAggStarRun *r, int d)
{
	return sift_star_preserves_dim(r->x->dim[d].mode) && r->found[d] == NULL && r->part[d] == 0 && !r->chunk_more[d] && !r->in_keys[d] && r->radix[d] != NULL && r->radix[d]->nnull > 0;
}

/* dimension d starts at the first chunk of the part: read again when reread */
static void
reset_dim(SiftAggStarRun *r, int d, uint32 part, bool reread)
{
	r->dirty[d] |= reread;
	if (reread)
		r->any_row[d] = false;
	r->part[d] = part;
	r->chunk[d] = 0;
	r->chunk_more[d] = r->keyed[d] = r->in_keys[d] = false;
}

static bool
next_dim_pass(SiftAggStarRun *r, int d)
{
	if (r->chunk_more[d] || (r->keyed[d] && !r->in_keys[d]))
	{
		r->in_keys[d] |= !r->chunk_more[d];
		r->chunk[d]++;
		r->dirty[d] = true;
		return true;
	}
	if (r->part[d] + 1 < r->nparts[d])
	{
		reset_dim(r, d, r->part[d] + 1, true);
		return true;
	}
	reset_dim(r, d, 0, r->part[d] != 0 || r->chunk[d] != 0 || r->in_keys[d]);
	return false;
}

/* The odometer of the passes: streamed chunks of a part, its distinct-keys pass, its parts, then the next dimension's */
static bool
next_pass(SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
		if (next_dim_pass(r, d))
			return true;
	return false;
}

/* the passes read dimension d again, in parts, chunks or a pass of its keys: the rows of the table of a pass no fact row matched are known at its end, those of a dimension read once at the last pass */
static bool
dim_split(const SiftAggStarRun *r, int d)
{
	return r->nparts[d] > 1 || r->chunk[d] > 0 || r->chunk_more[d] || (r->keyed[d] && !r->in_keys[d]);
}

void
sift_agg_star_fact(SiftAggStarRun *r, const SiftAggSpec *spec, const SiftAggFoundFact *fact, const struct SiftAggScanSrc *src)
{
	r->fact_src = src;
	if (sift_agg_found_serves(spec, fact))
		r->fact = *fact;
	if (fact->heap != NULL && spec->ext != NULL && spec->ext->ndims == 1 &&
		spec->ext->dim[0].mode == SAGG_J_LEFT_EQUI && spec->indexqual == NIL &&
		spec->vqual == NIL && spec->jsonqual == NIL && spec->route == NULL && !OidIsValid(spec->text_indexoid))
		r->unfiltered_fact_rows = fact->heap->rd_rel->reltuples;
}

bool
sift_agg_star_immutable(const SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
		if (sift_star_preserves_dim(r->x->dim[d].mode))
			return false;
	return true;
}

bool
sift_agg_star_reusable(const SiftAggStarRun *r)
{
	if (!sift_agg_star_immutable(r))
		return false;
	for (int d = 0; d < r->x->ndims; d++)
		if (r->ps[d] != NULL && r->ps[d]->chgParam != NULL)
			return false;
	return true;
}

bool
sift_agg_star_found_col(const SiftAggStarRun *r, int d, SiftAggCol *col)
{
	if (r->found[d] != NULL)
		*col = sift_agg_found_col(r->found[d]);
	return r->found[d] != NULL;
}

const SiftAggFoundStats *sift_agg_star_found_stats(const SiftAggStarRun *r) { return &r->fstats; }

static bool
dim_skips_fact(const SiftAggStarRun *r, int d)
{
	return r->x->probe_empty != SAGG_EMPTY_ALL && ((r->x->dim_empty_none >> d) & 1) &&
		r->found[d] == NULL && r->dim[d].nrows == 0 && r->dim[d].nnull == 0;
}

static bool
dim_none_empty(const SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
		if (sift_star_preserves_dim(r->x->dim[d].mode))
			return false;
	for (int d = 0; d < r->x->nmain; d++)
		if (dim_skips_fact(r, d) && sift_star_emptied_by_dim(r->x->dim[d].mode))
			return true;
	return false;
}

static void update_pair_empty(SiftAggStarRun *r);

bool
sift_agg_star_joins_none(const SiftAggStarRun *r)
{
	const int	n = r->x->elem.semi ? r->x->nmain : r->x->td_after;

	if (dim_none_empty(r))
		return true;
	if (r->x->empty_reads == SAGG_EMPTY_ALL || r->x->probe_empty == SAGG_EMPTY_ALL)
		return false;
	if (r->pair_empty && !r->x->quals_first && !r->x->key_raises &&
		r->x->empty_reads == SAGG_EMPTY_NONE && r->x->probe_empty == SAGG_EMPTY_NONE)
		return true;
	/* An outer-first merge can skip the fact scan and still emit the preserved NULL-key rows. */
	for (int d = 0; d < n; d++)
		if (((r->x->dim_null_skips_fact >> d) & 1) && !sift_agg_probe_reads_empty(r->x->probe_empty, r->dim[d].nnull) &&
			r->nparts[d] == 1 && r->chunk[d] == 0 && r->dim[d].nrows == 0 && streams_nulls(r, d))
			return true;
	for (int d = 0; d < r->x->nmain && !sift_star_preserves_dim(r->x->dim[d].mode); d++)
	{
		const uint32 bit = UINT32_C(1) << d;
		const uint32 any_row = d < n ? r->x->dim_empty_none : r->x->td_empty_any_row;

		if ((d < n || (r->x->td_empty_none & bit)) &&
			r->found[d] == NULL &&
			((r->dim[d].nrows == 0 &&
			  (!(any_row & bit) || r->dim[d].nnull == 0) &&
			  sift_star_emptied_by_dim(r->x->dim[d].mode)) ||
			 (r->x->dim[d].mode == SAGG_J_ANTI_EQUI && r->x->dim[d].nkeys == 0 &&
			  r->x->on[d] == NIL && r->dim[d].nrows > 0)))
			return true;
	}
	return false;
}

static void
record_dim_bytes(SiftAggStarRun *r)
{
	uint64 live = 0, peak = 0;

	for (int d = 0; d < r->x->ndims; d++)
		if (r->have[d]) { live += r->dim[d].bytes; peak = Max(peak, sift_star_dim_peak_extra(&r->dim[d])); }
	r->bytes = Max(r->bytes, live + peak);
	if (peak > 0) sift_agg_budget_update(r->exec_budget, SIFT_AMEM_DIM, &r->tracked_dim, live + peak);
	sift_agg_budget_update(r->exec_budget, SIFT_AMEM_DIM, &r->tracked_dim, live);
}

static bool
plan_may_raise(const Plan *p)
{
	if (p == NULL)
		return false;
	if (agg_node_may_raise((Node *) p->targetlist) || agg_node_may_raise((Node *) p->qual))
		return true;
	if (plan_may_raise(outerPlan(p)) || plan_may_raise(innerPlan(p)))
		return true;
	if (IsA(p, Append) || IsA(p, MergeAppend))
	{
		List	   *plans = IsA(p, Append) ? ((const Append *) p)->appendplans : ((const MergeAppend *) p)->mergeplans;
		ListCell   *lc;

		foreach(lc, plans)
			if (plan_may_raise((const Plan *) lfirst(lc)))
				return true;
	}
	else if (IsA(p, SubqueryScan))
	{
		if (plan_may_raise(((const SubqueryScan *) p)->subplan))
			return true;
	}
	return false;
}

static bool
dim_is_strict(const SiftAggStarRun *r, int d)
{
	return d < r->x->nmain && sift_star_emptied_by_dim(r->x->dim[d].mode);
}

static double
dim_plan_cost(const SiftAggStarRun *r, int d)
{
	return (r->ps[d] != NULL && r->ps[d]->plan != NULL) ? r->ps[d]->plan->total_cost : 0.0;
}

static SiftStarOpen
star_open(SiftAggStarRun *r, uint32 pass, uint32 scans)
{
	bool		preserves = false;
	bool		any_raises = false;
	bool		emptied = false;
	int			split = 0;
	int		   *order;
	int			norder = 0;

	if (pass == 0)
		for (int d = 0; d < r->x->ndims; d++)
			reset_dim(r, d, 0, true);
	else if (!next_pass(r))
		return SSO_DONE;
	r->passes = pass + 1;
	r->scans_left = scans;
	for (int d = 0; d < r->x->ndims; d++)
	{
		preserves |= sift_star_preserves_dim(r->x->dim[d].mode);
		if (r->dirty[d])
			free_dim(r, d);
		if (d != r->deferred && r->x->dim[d].guard_dims == 0 && r->dirty[d] &&
			r->ps[d] != NULL && plan_may_raise(r->ps[d]->plan))
			any_raises = true;
	}
	if (r->deferred >= 0)
		r->dim[r->deferred] = (SiftStarDim) {0};
	/* Build unguarded strict fact-filtering dims first, cheapest total_cost first, unless a subplan may raise. */
	order = (int *) palloc(sizeof(int) * Max(r->x->ndims, 1));
	for (int d = 0; d < r->x->ndims; d++)
	{
		if (d != r->deferred && r->x->dim[d].guard_dims == 0 && r->dirty[d])
		{
			const bool	bnd_d = OidIsValid(r->x->dim[d].scope_summary_oid);
			const bool	sd = !any_raises && dim_is_strict(r, d);
			const double cd = sd ? dim_plan_cost(r, d) : 0.0;
			int			pos = norder;

			while (pos > 0)
			{
				const int	p = order[pos - 1];
				const bool	bnd_p = OidIsValid(r->x->dim[p].scope_summary_oid);
				const bool	sp = !any_raises && dim_is_strict(r, p);
				const double cp = sp ? dim_plan_cost(r, p) : 0.0;

				if ((!bnd_d && bnd_p) || (bnd_d == bnd_p && ((sd && !sp) || (sd && sp && cd < cp))))
				{
					order[pos] = p;
					pos--;
				}
				else
					break;
			}
			order[pos] = d;
			norder++;
		}
	}
	for (int i = 0; i < norder; i++)
	{
		const int	d = order[i];

		if (emptied)
			skip_dim(r, d);
		else
		{
			build_dim(r, d, pass);
			if (!preserves && !any_raises && r->x->probe_empty != SAGG_EMPTY_ALL && dim_is_strict(r, d) &&
				r->found[d] == NULL && r->dim[d].nrows == 0 && r->dim[d].nnull == 0)
				emptied = true;
		}
	}
	pfree(order);
	for (int d = 0; d < r->x->ndims; d++)
		if (d != r->deferred && r->x->dim[d].guard_dims != 0)
		{
			if (emptied || !guards_ok(r, d))
				skip_dim(r, d);
			else if (r->dirty[d])
				build_dim(r, d, pass);
		}
	sift_mem_used(&r->mt);
	for (int d = 0; d < r->x->ndims; d++)
		split += dim_split(r, d);
	record_dim_bytes(r);
	update_pair_empty(r);
	if (split > 1 && preserves)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("more than one star join dimension exceeded its work_mem budget"),
						errhint("Increase work_mem or run the statement with sift.enable_agg = off.")));
	{
		const int	n = r->x->elem.semi ? r->x->nmain : r->x->td_after;

		for (int d = 0; d < n; d++)
			if (sift_star_preserves_only_dim(r->x->dim[d].mode) &&
				r->found[d] == NULL && r->dim[d].nrows == 0 &&
				!streams_nulls(r, d) && !sift_agg_probe_reads_empty(r->x->probe_empty, r->dim[d].nnull))
				return dim_skips_fact(r, d) ? SSO_EMPTY : sift_agg_first_row_open(r->x, r->first);
	}
	if (!preserves && dim_none_empty(r))
		return SSO_EMPTY;
	return !preserves && sift_agg_star_joins_none(r) ? sift_agg_first_row_open(r->x, r->first) : SSO_SCAN;
}

SiftStarOpen sift_agg_star_open(SiftAggStarRun *r, uint32 pass, uint32 scans) { r->deferred = -1; return star_open(r, pass, scans); }

SiftStarOpen
sift_agg_star_open_deferred(SiftAggStarRun *r, uint32 scans, int d)
{
	r->deferred = d;
	if (d >= 0)
		r->nparts[d] = 1;
	return star_open(r, 0, scans);
}

void
sift_agg_star_open_raw(SiftAggStarRun *r)
{
	const int d = r->deferred;

	if (d < 0 || !r->dirty[d])
		return;
	if (guards_ok(r, d))
		build_dim(r, d, (r->nparts[d] > 1 || r->chunk[d] > 0) ? 1 : 0);
	else
		skip_dim(r, d);
	r->dirty[d] = false;
	record_dim_bytes(r);
	update_pair_empty(r);
	sift_mem_used(&r->mt);
}

bool
sift_agg_star_next_raw(SiftAggStarRun *r)
{
	const int d = r->deferred;

	if (d < 0 || !dim_split(r, d) || !next_dim_pass(r, d))
		return false;
	sift_agg_star_open_raw(r);
	return true;
}

PlanState *
sift_agg_star_dim_ps(const SiftAggStarRun *r, int d)
{
	return (r != NULL && d >= 0 && d < r->x->ndims) ? r->ps[d] : NULL;
}

const List *
sift_agg_star_dim_states(const SiftAggStarRun *r)
{
	return (r != NULL && r->css != NULL) ? r->css->custom_ps : NIL;
}

static void emit_nulls(void *ctx, int d, const SiftStarDim *batch) { sift_agg_pipe_unmatched(ctx, d, batch); }

static void
stream_nulls(SiftAggStarRun *r, int d, SiftAggPipe *p)
{
	SiftStarShape sh;

	sift_star_shape_of(r->x, d, dim_budget(r, d), &sh);
	sift_star_radix_stream_nulls(r->radix[d], &sh, d, emit_nulls, p);
}

void
sift_agg_star_scan_end(SiftAggStarRun *r, SiftAggPipe *p)
{
	bool		last = true;

	if (r->deferred >= 0)
	{
		sift_agg_pipe_finish(p);
		return;
	}
	if (--r->scans_left > 0)
		return;
	for (int d = 0; d < r->x->ndims; d++)
		last &= !r->chunk_more[d] && (!r->keyed[d] || r->in_keys[d]) && r->part[d] + 1 >= r->nparts[d];
	p->held = 0;
	for (int d = 0; d < r->x->ndims; d++)
		if (!last && !dim_split(r, d))
			p->held |= UINT32_C(1) << d;
		else if (streams_nulls(r, d))
			stream_nulls(r, d, p);
	sift_agg_pipe_finish(p);
}

void
sift_agg_star_attach(const SiftAggStarRun *r, SiftAggPipe *p)
{
	for (int d = 0; d < r->x->ndims; d++)
	{
		p->dim[d] = &r->dim[d];
		p->found[d] = r->found[d];
		p->nparts[d] = r->nparts[d];
		p->part[d] = r->part[d];
	}
}

static bool dim_limited(const SiftAggStarRun *r, int d) { return r->nparts[d] > 1 || r->chunk_more[d] || r->keyed[d]; }
const SiftStarDim *sift_agg_star_dim_try(const SiftAggStarRun *r, int d) { return r != NULL && r->have[d] && r->found[d] == NULL && !dim_limited(r, d) ? &r->dim[d] : NULL; }

const SiftStarDim *
sift_agg_star_dim(const SiftAggStarRun *r, int d)
{
	if (r != NULL && dim_limited(r, d))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("a lookup dimension of an EXISTS exceeded work_mem"),
						errhint("Increase work_mem or run the statement with sift.enable_agg = off.")));
	return sift_agg_star_dim_try(r, d);
}

bool
sift_agg_star_one_pass(const SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
		if (r->nparts[d] > 1 || r->chunk_more[d] || (r->keyed[d] && !r->in_keys[d]) || streams_nulls(r, d))
			return false;
	return true;
}

uint64 sift_agg_star_dim_budget(const SiftAggStarRun *r, int d) { return dim_budget(r, d); }
void sift_agg_star_free_dim(SiftAggStarRun *r, int d) { free_dim(r, d); }

uint32 sift_agg_star_passes(const SiftAggStarRun *r) { return r->passes; }
uint32 sift_agg_star_shared(const SiftAggStarRun *r) { return r->nshared; }
uint32 sift_agg_star_key_filters(const SiftAggStarRun *r) { return r->key_filters; }

uint64 sift_agg_star_leaf_reads(const SiftAggStarRun *r) { uint64 n = 0; for (int d = 0; d < r->x->ndims; d++) n += r->leaves[d] != NULL ? sift_agg_dim_leaves_reads(r->leaves[d]) : 0; return n; }
bool sift_agg_star_cache(const SiftAggStarRun *r, uint32 *hits, uint32 *built) { *hits = r->hits; *built = r->built; return *hits + *built > 0; }

static bool
filters_fact(const SiftAggStarRun *r, int d)
{
	const SiftAggJoinMode mode = r->x->dim[d].mode;

	if (d >= (r->x->elem.semi ? r->x->nmain : r->x->td_after) && !r->x->elem.semi)
		return false;
	for (int e = 0; e < d; e++)
		if (sift_star_preserves_dim(r->x->dim[e].mode))
			return false;
	if (sift_star_preserves_dim(mode) && !(mode == SAGG_J_RIGHT_EQUI && !r->x->unnest && r->x->empty_reads != SAGG_EMPTY_ALL && r->x->on[d] == NIL))
		return false;
	return r->found[d] == NULL && !r->x->quals_first && !r->x->key_raises &&
		(sift_star_emptied_by_dim(mode) || mode == SAGG_J_RIGHT_EQUI) && (!r->x->cut_equi_only || !sift_star_period(mode));
}

static SiftStarIntersectIn
intersect_in(const SiftAggStarRun *r, bool *pushes)
{
	for (int d = 0; d < r->x->ndims; d++)
		pushes[d] = filters_fact(r, d);
	return (SiftStarIntersectIn) {.x = r->x,.dim = r->dim,.have = r->have,.pushes = pushes,.found = r->found,.budget = r->budget};
}

static void update_pair_empty(SiftAggStarRun *r) { bool p[SIFT_STAR_MAX_DIMS]; const SiftStarIntersectIn in = intersect_in(r, p); r->pair_empty = sift_star_intersect_empty(&in); }
void sift_agg_star_update_pair_empty(SiftAggStarRun *r) { update_pair_empty(r); }

static int collect_pushes(const SiftAggStarRun *r, SiftAggSrc src, bool fit, int *slot, const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push) { bool p[SIFT_STAR_MAX_DIMS]; const SiftStarIntersectIn in = intersect_in(r, p); return sift_star_intersect_pushes(&in, src, fit, slot, xdim, dim, key, push); }

int sift_agg_star_attr_pushes(const SiftAggStarRun *r, int *att, const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push) { return collect_pushes(r, SAGG_SRC_ATTR, true, att, xdim, dim, key, push); }
int sift_agg_star_elem_pushes(const SiftAggStarRun *r, int *elem, const SiftStarDim **dim, int *key, SiftStarPush *push) { return collect_pushes(r, SAGG_SRC_ELEM, false, elem, NULL, dim, key, push); }

void sift_agg_star_add_key_filters(SiftAggStarRun *r, uint32 columns) { r->key_filters += columns; }
void sift_agg_star_set_key_filters(SiftAggStarRun *r, uint32 columns) { r->key_filters = columns; }
void sift_agg_star_set_budget(SiftAggStarRun *r, SiftAggBudget *b) { r->exec_budget = b; }
void sift_agg_star_close(SiftAggStarRun *r)
{
	for (int d = 0; d < r->x->ndims; d++)
	{
		if (r->leaves[d] != NULL) sift_agg_dim_leaves_close(r->leaves[d]);
		free_dim(r, d);
		r->dc[d] = NULL; r->found[d] = NULL;
		sift_star_radix_free(r->radix[d]); r->radix[d] = NULL;
		r->nparts[d] = 1; reset_dim(r, d, 0, true);
	}
	r->deferred = -1; r->pair_empty = false;
	sift_agg_budget_update(r->exec_budget, SIFT_AMEM_DIM, &r->tracked_dim, 0);
	MemoryContextReset(r->cx); sift_mem_release_os(r->bytes);
}
