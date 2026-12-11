/*
 * col/f2/rowbuf/reorder.c - the rows of a row buffer dropped or put in another order (col/f2/rowbuf/rowbuf.h): the arrays of the elements of each group follow their rows.
 */
#include "core/host.h"

#include "col/f2/rowbuf/rowbuf.h"

/* The arrays of a column of elements are made when its group first holds an element */
static void
release(void *p)
{
	if (p != NULL)
		pfree(p);
}

/* The values of column c (a row each, or an element) at positions src_start[k] .. + cnt[k] for k < n, one block after the other */
static void
gather_column(SiftRowBuf *rb, int c, const uint32 *src_start, const uint32 *cnt, int n, uint32 total)
{
	uint32		cap = Max(total, 1);
	bool	   *isnull = MemoryContextAllocZero(rb->cx, cap * sizeof(bool));
	uint8	   *tag = MemoryContextAllocZero(rb->cx, cap);
	void	   *vals = NULL;
	uint32	   *slen = NULL;
	const char **xpay = rb->xpay[c] ? MemoryContextAllocZero(rb->cx, cap * sizeof(char *)) : NULL;
	uint32	   *xplen = rb->xplen[c] ? MemoryContextAllocZero(rb->cx, cap * sizeof(uint32)) : NULL;
	uint32		at = 0;

	if (rb->kinds[c] == SIFT_CELL_INT)
		vals = MemoryContextAllocZero(rb->cx, cap * sizeof(int64));
	else if (rb->kinds[c] == SIFT_CELL_F8)
		vals = MemoryContextAllocZero(rb->cx, cap * sizeof(double));
	else
	{
		vals = MemoryContextAllocZero(rb->cx, cap * sizeof(char *));
		slen = MemoryContextAllocZero(rb->cx, cap * sizeof(uint32));
	}
	for (int k = 0; k < n; k++)
		for (uint32 j = 0; j < cnt[k]; j++, at++)
		{
			uint32		from = src_start[k] + j;

			isnull[at] = rb->isnull[c][from];
			tag[at] = rb->tag[c][from];
			if (rb->kinds[c] == SIFT_CELL_INT)
				((int64 *) vals)[at] = rb->i[c][from];
			else if (rb->kinds[c] == SIFT_CELL_F8)
				((double *) vals)[at] = rb->f[c][from];
			else
			{
				((const char **) vals)[at] = rb->s[c][from];
				slen[at] = rb->slen[c][from];
			}
			if (xpay != NULL)
			{
				xpay[at] = rb->xpay[c][from];
				xplen[at] = rb->xplen[c][from];
			}
		}
	release(rb->isnull[c]);
	release(rb->tag[c]);
	rb->isnull[c] = isnull;
	rb->tag[c] = tag;
	if (rb->kinds[c] == SIFT_CELL_INT)
	{
		release(rb->i[c]);
		rb->i[c] = vals;
	}
	else if (rb->kinds[c] == SIFT_CELL_F8)
	{
		release(rb->f[c]);
		rb->f[c] = vals;
	}
	else
	{
		release(rb->s[c]);
		release(rb->slen[c]);
		rb->s[c] = vals;
		rb->slen[c] = slen;
	}
	if (xpay != NULL)
	{
		release(rb->xpay[c]);
		release(rb->xplen[c]);
		rb->xpay[c] = xpay;
		rb->xplen[c] = xplen;
	}
	rb->ecap[c] = cap;
}

/* The rows are in the order perm[0..n): the elements of each group follow them (before the rows' own arrays are permuted, which the starts are read from) */
static void
reorder_elements(SiftRowBuf *rb, const int *perm)
{
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];
		uint32	   *src = palloc(Max(rb->n, 1) * sizeof(uint32)),
				   *cnt = palloc(Max(rb->n, 1) * sizeof(uint32)),
				   *start = rb->estart[g];
		uint32		total = 0;

		for (int k = 0; k < rb->n; k++)
		{
			src[k] = start[perm[k]];
			cnt[k] = start[perm[k] + 1] - start[perm[k]];
		}
		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
			gather_column(rb, rb->children[k], src, cnt, rb->n, rb->nelem[g]);
		for (int k = 0; k < rb->n; k++)
		{
			start[k] = total;
			total += cnt[k];
		}
		start[rb->n] = total;
		pfree(src);
		pfree(cnt);
	}
}

typedef struct SubMove
{
	SubTransactionId sub;
	SubTransactionId to;
} SubMove;

/* An aborted subtransaction's rows go; those of a released one are its parent's from now on */
static bool
sub_drops(SiftRowBuf *rb, int r, void *arg)
{
	const SubMove *m = arg;

	if (rb->subxid[r] != m->sub)
		return false;
	if (m->to == 0)
		return true;
	rb->subxid[r] = m->to;
	return false;
}

int
sift_rowbuf_drop_sub(SiftRowBuf *rb, SubTransactionId sub, SubTransactionId to, bool ordered)
{
	int			first = rb->n;
	SubMove		m = {sub, to};

	if (!ordered)
		return sift_rowbuf_drop_if(rb, sub_drops, &m);
	while (first > 0 && rb->subxid[first - 1] == sub)
		first--;
	if (to != 0)
	{
		for (int r = first; r < rb->n; r++)
			rb->subxid[r] = to;
		return 0;
	}
	int			dropped = rb->n - first;

	if (dropped == 0)
		return 0;
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];

		rb->nelem[g] = rb->estart[g][first];
	}
	rb->n = first;
	return dropped;
}

/* Row src of the arrays of the rows put in the place of row dst (the values of the elements stay where they are) */
static void
move_row(SiftRowBuf *rb, int dst, int src)
{
	rb->tid[dst] = rb->tid[src];
	rb->xmin[dst] = rb->xmin[src];
	rb->cmin[dst] = rb->cmin[src];
	rb->subxid[dst] = rb->subxid[src];
	memcpy(rb->keys[dst], rb->keys[src], SIFT_BOUND_BYTES);
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c))
			continue;
		rb->isnull[c][dst] = rb->isnull[c][src];
		rb->tag[c][dst] = rb->tag[c][src];
		if (rb->kinds[c] == SIFT_CELL_INT)
			rb->i[c][dst] = rb->i[c][src];
		else if (rb->kinds[c] == SIFT_CELL_F8)
			rb->f[c][dst] = rb->f[c][src];
		else
		{
			rb->s[c][dst] = rb->s[c][src];
			rb->slen[c][dst] = rb->slen[c][src];
		}
		if (rb->xpay[c] != NULL)
		{
			rb->xpay[c][dst] = rb->xpay[c][src];
			rb->xplen[c][dst] = rb->xplen[c][src];
		}
	}
}

int
sift_rowbuf_drop_if(SiftRowBuf *rb, SiftRowDrop drop, void *arg)
{
	int			keep = 0,
				dropped = 0;
	uint32	   *total = rb->estart ? palloc0(rb->ncols * sizeof(uint32)) : NULL;

	for (int r = 0; r < rb->n; r++)
	{
		if (drop(rb, r, arg))
		{
			dropped++;
			continue;
		}
		for (int gi = 0; gi < rb->ngroups; gi++)
		{
			int			g = rb->groups[gi];
			uint32		from = rb->estart[g][r],
						cnt = rb->estart[g][r + 1] - from;

			for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1] && from != total[g]; k++)
			{
				int			c = rb->children[k];

				memmove(&rb->isnull[c][total[g]], &rb->isnull[c][from], cnt * sizeof(bool));
				memmove(&rb->tag[c][total[g]], &rb->tag[c][from], cnt);
				if (rb->kinds[c] == SIFT_CELL_INT)
					memmove(&rb->i[c][total[g]], &rb->i[c][from], cnt * sizeof(int64));
				else if (rb->kinds[c] == SIFT_CELL_F8)
					memmove(&rb->f[c][total[g]], &rb->f[c][from], cnt * sizeof(double));
				else
				{
					memmove(&rb->s[c][total[g]], &rb->s[c][from], cnt * sizeof(char *));
					memmove(&rb->slen[c][total[g]], &rb->slen[c][from], cnt * sizeof(uint32));
				}
				if (rb->xpay[c] != NULL)
				{
					memmove(&rb->xpay[c][total[g]], &rb->xpay[c][from], cnt * sizeof(char *));
					memmove(&rb->xplen[c][total[g]], &rb->xplen[c][from], cnt * sizeof(uint32));
				}
			}
			rb->estart[g][keep] = total[g];
			total[g] += cnt;
		}
		if (keep != r)
			move_row(rb, keep, r);
		keep++;
	}
	rb->n = keep;
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];

		rb->estart[g][keep] = total[g];
		rb->nelem[g] = total[g];
	}
	if (total != NULL)
		pfree(total);
	return dropped;
}

void
sift_rowbuf_drop_at(SiftRowBuf *rb, int row)
{
	Assert(sift_rowbuf_drops_move_last(rb));
	if (row != rb->n - 1)
		move_row(rb, row, rb->n - 1);
	rb->n--;
}

/* Column by column, each array gathered once into a new one that replaces it */
#define PERMUTE(arr, T) \
	do { \
		T *to = MemoryContextAlloc(rb->cx, Max(rb->max, 1) * sizeof(T)); \
		for (int r = 0; r < rb->n; r++) to[r] = (arr)[perm[r]]; \
		pfree(arr); \
		(arr) = to; \
	} while (0)

void
sift_rowbuf_permute(SiftRowBuf *rb, const int *perm)
{
	if (rb->estart != NULL)
		reorder_elements(rb, perm);
	PERMUTE(rb->tid, uint64);
	PERMUTE(rb->xmin, uint32);
	PERMUTE(rb->cmin, uint32);
	PERMUTE(rb->subxid, SubTransactionId);
	{
		uint8	  (*to)[SIFT_BOUND_BYTES] = MemoryContextAlloc(rb->cx, Max(rb->max, 1) * (Size) SIFT_BOUND_BYTES);

		for (int r = 0; r < rb->n; r++)
			memcpy(to[r], rb->keys[perm[r]], SIFT_BOUND_BYTES);
		pfree(rb->keys);
		rb->keys = to;
	}
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c))
			continue;
		PERMUTE(rb->isnull[c], bool);
		PERMUTE(rb->tag[c], uint8);
		if (rb->kinds[c] == SIFT_CELL_INT)
			PERMUTE(rb->i[c], int64);
		else if (rb->kinds[c] == SIFT_CELL_F8)
			PERMUTE(rb->f[c], double);
		else
		{
			PERMUTE(rb->s[c], const char *);
			PERMUTE(rb->slen[c], uint32);
		}
		if (rb->xpay[c] != NULL)
		{
			PERMUTE(rb->xpay[c], const char *);
			PERMUTE(rb->xplen[c], uint32);
		}
	}
}
