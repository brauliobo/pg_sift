/*
 * col/f2/cube/build_l1.c - encodes, flushes and resets the open level-1 node of a key and folds it into the key's level-2 cubes.
 */
#include "core/host.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "col/f2/cube/build_int.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/opt_stream.h"

static void
node_append(SiftScopeBuild *b, const NodeRec *n)
{
	if (b->nnodes == b->capnodes)
	{
		b->capnodes = b->capnodes == 0 ? 64 : b->capnodes * 2;
		/* check-memory: allow L1 node directory may exceed 1 GiB at large key/granule scale */
		b->nodes = b->nodes == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) b->capnodes * sizeof(NodeRec)) : repalloc_huge(b->nodes, (Size) b->capnodes * sizeof(NodeRec));
	}
	b->nodes[b->nnodes++] = *n;
}

static bool roll_day_to_month(const SiftScopeBuild *b)
{
	return b->spec.time_leaf >= 0 && (sift_sbld_l1_meas_only(b) ||
						   (b->spec.shape.ndims == 0 && b->spec.shape.nrollups == 0 && b->spec.shape.ndsets == 0));
}

void
sift_sbld_encode_l1_node(SiftScopeBuild *b, KeyAcc *k, NodeRec *n, StringInfo blk)
{
	SiftScopeL1Node *d = &n->d;
	bool		has_members = !k->members_unknown;
	bool		excl = k->l1_excl != NULL && k->l1_excl->all.row_count > 0;

	memset(n, 0, sizeof(*n));
	initStringInfo(blk);
	d->flags = k->impure ? SIFT_L1_HAS_IMPURE : SIFT_L1_ALL_PURE;
	if (b->spec.l1_full_shape)
		d->flags |= SIFT_L1_FULL_SHAPE;
	d->member_lo = k->mlo;
	d->member_hi = k->mhi;
	d->member_count = k->mcount;
	if (has_members && k->nmembers > 0)
		k->nmembers = sift_i64_sort_unique(k->members, k->nmembers);
	sift_sbld_l1_materialize(b, k);
	if (roll_day_to_month(b) && k->l1_days.n > 0)
		sift_smonth_from_days(&k->l1_months, sift_sbld_l1_shape(b), &k->l1_days);
	if (excl && sift_sbld_l1_meas_only(b) && k->l1_excl->days.n > 0)
		sift_smonth_from_days(&k->l1_excl->months, sift_sbld_l1_shape(b), &k->l1_excl->days);
	sift_smonth_sort(&k->l1_months);
	sift_l1_encode_full_ex(blk, d, k->refs, k->nrefs, has_members ? k->members : NULL, has_members ? k->nmembers : 0, NULL, 0,
						   &k->l1_all, &k->l1_months, &k->l1_days,
						   excl ? &k->l1_excl->all : NULL, excl ? &k->l1_excl->months : NULL, excl ? &k->l1_excl->days : NULL,
						   b->spec.no_opt_streams ? 2U : sift_ext_top2_key_min(k->l1_all.row_count));
	k->has_null_time |= b->spec.time_leaf >= 0 && !sift_scope_months_cover(&k->l1_months, d->row_count);
	n->block_len = blk->len;
	n->pm_ord = k->ord;
	n->first_arrival = k->first_arrival;
	n->part_id = k->open_part_id;
	n->part_gen = k->open_part_gen;
	b->stats.l1_flushes++;
	k->member_total += d->member_count;
}

static void
open_node_reset(SiftScopeBuild *b, KeyAcc *k, bool release)
{
	k->first_arrival = k->narrivals;
	k->nrefs = 0;
	k->impure = false;
	k->mcount = 0;
	k->nmembers = 0;
	k->members_unknown = false;
	if (!release)
	{
		sift_scube_clear(&k->l1_all);
		sift_smonth_clear(&k->l1_months);
		sift_sday_clear(&k->l1_days);
		k->l1_rows.len = 0;
		if (k->l1_excl != NULL)
		{
			sift_scube_clear(&k->l1_excl->all);
			sift_smonth_clear(&k->l1_excl->months);
			sift_sday_clear(&k->l1_excl->days);
		}
		return;
	}
	sift_sbld_release_open_l1(k);
	sift_scube_init_group(&k->l1_all, sift_sbld_l1_shape(b));
}

void
sift_sbld_release_open_l1(KeyAcc *k)
{
	sift_scube_free(&k->l1_all);
	sift_smonth_free(&k->l1_months);
	sift_sday_free(&k->l1_days);
	sift_sbld_excl_free(&k->l1_excl);
	if (k->l1_rows.data != NULL)
		pfree(k->l1_rows.data);
	memset(&k->l1_rows, 0, sizeof(k->l1_rows));
	if (k->members != NULL)
		pfree(k->members);
	k->members = NULL;
	k->nmembers = k->capmembers = 0;
	k->nrefs = 0;
}

/*
 * Writes the open node of a key to the level-1 pool and folds its cubes into the key's running level-2 cubes. release: the arrays of the open
 * node go back to the allocator (an eviction wants the bytes back; a full node is followed by another that fills the same arrays)
 */
void
sift_sbld_fold_l1_to_l2(SiftScopeBuild *b, KeyAcc *k)
{
	const bool	excl = k->l1_excl != NULL && k->l1_excl->all.row_count > 0;
	const bool	l1_meas = sift_sbld_l1_meas_only(b);

	if (excl)
		sift_sbld_ensure_excl(b, k);
	if (!l1_meas)
	{
		sift_scube_merge(&k->l2_all, &k->l1_all, NULL);
		if (excl)
			sift_scube_merge(&k->excl->all, &k->l1_excl->all, NULL);
	}
	if (k->l2_from_l1)
		return;
	if (!l1_meas)
		sift_smonth_merge(&k->l2_months, b->spec.shape, &k->l1_months, NULL);
	sift_sday_merge(&k->l2_days, b->spec.shape, &k->l1_days, NULL);
	if (excl)
	{
		if (!l1_meas)
			sift_smonth_merge(&k->excl->months, b->spec.shape, &k->l1_excl->months, NULL);
		sift_sday_merge(&k->excl->days, b->spec.shape, &k->l1_excl->days, NULL);
	}
}

void
sift_sbld_flush_l1(SiftScopeBuild *b, KeyAcc *k, bool release)
{
	NodeRec		n;
	StringInfoData blk;

	if (k->nrefs == 0)
		return;
	sift_sbld_encode_l1_node(b, k, &n, &blk);
	sift_sbld_fold_l1_to_l2(b, k);
	open_node_reset(b, k, release || (Size) MemoryContextMemAllocated(b->acc_cx, true) > b->acc_limit / 2);
	n.block_off = b->l1pool.len;
	sift_scpool_append(&b->l1pool, blk.data, blk.len);
	pfree(blk.data);
	node_append(b, &n);
}
