/*
 * col/f2/agg/proj/in_seek.c - the streams of a multi-value IN on the leading sort column (col/f2/agg/proj/in_seek.h).
 */
#include "core/host.h"

#include "col/f2/agg/proj/in_seek.h"
#include "core/cmp.h"

static int
const_cmp(const void *a, const void *b, void *arg)
{
	const SiftProjConst *x = a,
			   *y = b;
	SiftCellKind kind = *(const SiftCellKind *) arg;

	if (kind == SIFT_CELL_STR)
	{
		int			c = memcmp(x->s, y->s, Min(x->len, y->len));

		return c != 0 ? c : (x->len < y->len ? -1 : x->len > y->len);
	}
	if (kind == SIFT_CELL_F8)
		return sift_f8_cmp(x->f, y->f);
	return x->i < y->i ? -1 : x->i > y->i;
}

int
sift_agg_in_seek_values(const SiftProjPred *in, SiftProjConst *out)
{
	int			n = 0;
	SiftCellKind kind = in->kind;

	memcpy(out, in->vals, in->nvals * sizeof(*out));
	qsort_arg(out, in->nvals, sizeof(*out), const_cmp, &kind);
	for (int i = 0; i < in->nvals; i++)
		if (n == 0 || const_cmp(&out[n - 1], &out[i], &kind) != 0)
			out[n++] = out[i];
	return n;
}

void
sift_agg_in_seek_preds(const SiftProjPred *preds, int n, int in_idx, const SiftProjConst *val, SiftProjPred *out)
{
	memcpy(out, preds, n * sizeof(SiftProjPred));
	out[in_idx].op = SPO_EQ;
	out[in_idx].nvals = 1;
	out[in_idx].vals = val;
}

int
sift_agg_in_seek_pred_index(const SiftProjSpec *order, const SiftAggSortUse *use, const SiftProjPred *preds, int n)
{
	if (!use->in_merge)
		return -1;
	for (int i = 0; i < n; i++)
		if (preds[i].op == SPO_IN && preds[i].leaf == order->key[use->in_key_idx].leaf)
			return i;
	return -1;
}

SiftProjSpec
sift_agg_in_seek_order(const SiftAggProjQuery *q)
{
	SiftProjSpec s = {.nkeys = q->norder};

	memcpy(s.key, q->order, q->norder * sizeof(SiftProjKey));
	return s;
}
