/*
 * col/f2/agg/preagg_time.c - inverse half-open time-expression quals and domain-safety proofs for stored preagg.
 */
/* check-memory: allow-allocs the predicates of one statement, not the rows of the table */
#include "postgres.h"

#include "agg/qual/bqual.h"
#include "agg/qual/time_bounds.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/f2.h"
#include "col/f2/part/pin_scan.h"

#define PREAGG_QUAL_MAX_LEAVES 32

static void
init_bound_pred(SiftPreaggQual *q, int leaf_id, const SiftTimeBound *tb, SiftColOp op, int64 val, int nvals)
{
	q->kind = PQ_PRED;
	q->leaf_id = leaf_id;
	q->type = tb->vartype;
	q->attno = tb->attno;
	q->val = (SiftColValue) {.v.i = val};
	q->pred = (SiftColPred) {.col = 0, .op = op, .nvals = nvals, .vals = nvals > 0 ? &q->val : NULL};
	q->may_raise = tb->may_raise;
	q->safe_allow_inf = tb->safe_allow_inf;
	q->safe_lo = tb->safe_lo;
	q->safe_hi = tb->safe_hi;
}

bool
sift_agg_preagg_time_bound_qual(const Node *clause, SiftPreaggQual *q, int *nleaves)
{
	SiftTimeBound tb;

	if (!sift_agg_time_bound_of(clause, SIFT_AGG_BQ_RELID, NULL, &tb) || !tb.exact)
		return false;
	if (tb.empty)
	{
		if (*nleaves >= PREAGG_QUAL_MAX_LEAVES)
			return false;
		init_bound_pred(q, (*nleaves)++, &tb, SIFT_COLOP_IN, 0, 0);
		return true;
	}
	if (tb.has_lo && tb.has_hi)
	{
		if (*nleaves + 2 > PREAGG_QUAL_MAX_LEAVES)
			return false;
		q->kind = PQ_AND;
		q->nkids = 2;
		q->kids = palloc0(2 * sizeof(SiftPreaggQual));
		init_bound_pred(&q->kids[0], (*nleaves)++, &tb, SIFT_COLOP_GE, tb.lo, 1);
		init_bound_pred(&q->kids[1], (*nleaves)++, &tb, SIFT_COLOP_LT, tb.hi, 1);
		return true;
	}
	if (tb.has_lo || tb.has_hi)
	{
		if (*nleaves >= PREAGG_QUAL_MAX_LEAVES)
			return false;
		init_bound_pred(q, (*nleaves)++, &tb, tb.has_lo ? SIFT_COLOP_GE : SIFT_COLOP_LT, tb.has_lo ? tb.lo : tb.hi, 1);
		return true;
	}
	return false;
}

static bool
qual_pred_safe(const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggQual *q)
{
	const SiftSecDirEntry *zs;
	SiftZone	zv;
	int			col,
				phys;
	uint32		ng;

	if (!q->may_raise)
		return true;
	if (o->gd == NULL || o->part == NULL)
		return false;
	col = q->attno <= 0 ? -1 : sift_agg_preagg_qual_col(pb, o, q);
	if (col < 0)
		return false;
	phys = sift_f2_offer_leaf(o, col);
	if (phys < 0 || sift_f2_exc_has(pb->exc, pb->nexc, o->g, phys))
		return false;
	zs = sift_part_section(o->part, SEC_ZONES);
	ng = o->part->hdr.ngranules;
	if (zs == NULL || (uint32) phys >= o->part->hdr.ncols || o->g >= ng ||
		zs->len != (uint64) o->part->hdr.ncols * ng * sizeof(SiftZone))
		return false;
	sift_part_read_section_bytes(o->rel, o->part, zs, ((uint64) phys * ng + o->g) * sizeof(SiftZone), sizeof(SiftZone), &zv);
	if (zv.flags & SIFT_ZONE_NONE)
		return true;
	if (!sift_zone_has_int_range(&zv))
		return false;
	{
		const SiftTimeBound tb = {
			.vartype = q->type,
			.may_raise = true,
			.safe_allow_inf = q->safe_allow_inf,
			.safe_lo = q->safe_lo,
			.safe_hi = q->safe_hi
		};

		return sift_agg_time_bound_zone_safe(&tb, zv.min, zv.max);
	}
}

bool
sift_agg_preagg_quals_safe(const PartBind *pb, const SiftF2GranOffer *o)
{
	for (int k = 0; k < pb->nquals; k++)
	{
		const SiftPreaggQual *q = &pb->quals[k];

		if (q->kind == PQ_PRED)
		{
			if (!qual_pred_safe(pb, o, q))
				return false;
		}
		else
		{
			for (int i = 0; i < q->nkids; i++)
				if (q->kids[i].kind == PQ_PRED && !qual_pred_safe(pb, o, &q->kids[i]))
					return false;
		}
	}
	return true;
}
