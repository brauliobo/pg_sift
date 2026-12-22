/*
 * col/f2/agg/proj/pred.c - the tests of the cells of a projection for the predicates of a statement (col/f2/agg/proj/pred.h).
 */
#include "core/host.h"

#include "col/f2/agg/proj/pred.h"
#include "core/cmp.h"

static int
compare(const SiftProjPred *p, const SiftCell *c, const SiftProjConst *k)
{
	uint32		n = Min(c->slen, k->len);
	int			r;

	if (p->kind == SIFT_CELL_INT)
		return c->i < k->i ? -1 : c->i > k->i;
	if (p->kind == SIFT_CELL_F8)
		return sift_f8_cmp(c->f, k->f);
	r = n > 0 ? memcmp(c->s, k->s, n) : 0;
	return r != 0 ? r : (c->slen < k->len ? -1 : c->slen > k->len);
}

static bool
holds(SiftProjOp op, int cmp)
{
	switch (op)
	{
		case SPO_LT:
			return cmp < 0;
		case SPO_LE:
			return cmp <= 0;
		case SPO_EQ:
		case SPO_IN:
			return cmp == 0;
		case SPO_IS_NULL:
		case SPO_IS_NOT_NULL:
			return false;
		case SPO_GE:
			return cmp >= 0;
		case SPO_GT:
			return cmp > 0;
		default:
			return cmp != 0;
	}
}

bool
sift_proj_pred_pass(const SiftProjPred *p, const SiftCell *row)
{
	const SiftCell *c = &row[p->leaf];

	if (p->op == SPO_IS_NULL || p->op == SPO_IS_NOT_NULL)
		return c->isnull == (p->op == SPO_IS_NULL);
	if (c->isnull)
		return false;
	for (int k = 0; k < p->nvals; k++)
		if (holds((SiftProjOp) p->op, compare(p, c, &p->vals[k])))
			return true;
	return false;
}

bool
sift_proj_preds_pass(const SiftProjPred *p, int n, const SiftCell *row)
{
	for (int i = 0; i < n; i++)
		if (!sift_proj_pred_pass(&p[i], row))
			return false;
	return true;
}

bool
sift_proj_preds_decidable(const SiftProjPred *p, int n, const SiftCell *row)
{
	for (int i = 0; i < n; i++)
		if (row[p[i].leaf].tag != 0)
			return false;
	return true;
}

static bool
sift_proj_pred_past_end(const SiftProjKey *first, const SiftProjPred *p, int n, const SiftCell *row)
{
	if (first->desc || first->nulls_first)
		return false;
	for (int i = 0; i < n; i++)
	{
		if (p[i].leaf != first->leaf || p[i].nvals != 1 || (p[i].op != SPO_LT && p[i].op != SPO_LE && p[i].op != SPO_EQ))
			continue;
		if (row[p[i].leaf].tag != 0)
			continue;
		if (row[p[i].leaf].isnull || (p[i].op == SPO_EQ ? compare(&p[i], &row[p[i].leaf], &p[i].vals[0]) > 0 : !sift_proj_pred_pass(&p[i], row)))
			return true;
	}
	return false;
}

SiftProjRowVerdict
sift_proj_row_verdict(const SiftProjKey *first, const SiftProjPred *p, int n, const SiftCell *row)
{
	if (sift_proj_pred_past_end(first, p, n, row))
		return SRV_END;
	return sift_proj_preds_pass(p, n, row) || !sift_proj_preds_decidable(p, n, row) ? SRV_TAKE : SRV_SKIP;
}
