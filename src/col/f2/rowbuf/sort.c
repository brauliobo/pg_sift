/*
 * col/f2/rowbuf/sort.c - the order of the rows of a part (col/f2/rowbuf/rowbuf.h, sift_rowbuf_sort): the sort columns in turn, then the address.
 */
#include <math.h>

#include "core/host.h"

#include "col/f2/rowbuf/rowbuf.h"

static inline int
cmp_f8(double a, double b)
{
	if (isnan(a))
		return isnan(b) ? 0 : 1;
	if (isnan(b))
		return -1;
	return a < b ? -1 : a > b;
}

typedef struct SortCtx
{
	const SiftRowBuf *rb;
	const uint16 *cols;
	const uint8 *flags;
	int			ncols;
} SortCtx;

int
sift_rowbuf_cmp_val(const SiftRowBuf *rb, int c, int r1, int r2)
{
	if (rb->kinds[c] == SIFT_CELL_INT)
		return rb->i[c][r1] < rb->i[c][r2] ? -1 : rb->i[c][r1] > rb->i[c][r2];
	if (rb->kinds[c] == SIFT_CELL_F8)
		return cmp_f8(rb->f[c][r1], rb->f[c][r2]);
	{
		int			m = memcmp(rb->s[c][r1], rb->s[c][r2], Min(rb->slen[c][r1], rb->slen[c][r2]));

		return m != 0 ? (m < 0 ? -1 : 1) : (rb->slen[c][r1] < rb->slen[c][r2] ? -1 : rb->slen[c][r1] > rb->slen[c][r2]);
	}
}

static int
row_cmp(const void *a, const void *b, void *arg)
{
	const SortCtx *x = arg;
	const SiftRowBuf *rb = x->rb;
	int			r1 = *(const int *) a,
				r2 = *(const int *) b;

	for (int k = 0; k < x->ncols; k++)
	{
		int			c = x->cols[k];
		bool		n1 = rb->isnull[c][r1],
					n2 = rb->isnull[c][r2];
		int			cmp = 0;

		if (n1 || n2)
			cmp = n1 == n2 ? 0 : ((n1 ? 1 : -1) * ((x->flags[k] & SIFT_KEY_NULLS_FIRST) ? -1 : 1));
		else
			cmp = sift_rowbuf_cmp_val(rb, c, r1, r2) * ((x->flags[k] & SIFT_KEY_DESC) ? -1 : 1);
		if (cmp != 0)
			return cmp;
	}
	return rb->tid[r1] < rb->tid[r2] ? -1 : rb->tid[r1] > rb->tid[r2];
}

/* Rows that arrive in the order of a part (a load in key order, rows keyed by their address) need no sort and no permutation */
static bool
rows_ordered(const SiftRowBuf *rb, const SortCtx *ctx)
{
	for (int r = 1; r < rb->n; r++)
	{
		int			prev = r - 1;

		if (row_cmp(&prev, &r, (void *) ctx) > 0)
			return false;
	}
	return true;
}

/* A row with the order image of its first sort column when that is an integer: rows are compared by it first and by every sort column (row_cmp) only when it ties */
typedef struct KeyedRow
{
	int64		key;
	int			row;
} KeyedRow;

static int
keyed_cmp(const KeyedRow *a, const KeyedRow *b, const SortCtx *ctx)
{
	if (a->key != b->key)
		return a->key < b->key ? -1 : 1;
	return row_cmp(&a->row, &b->row, (void *) ctx);
}

#define ST_SORT sort_keyed
#define ST_ELEMENT_TYPE KeyedRow
#define ST_COMPARE_ARG_TYPE SortCtx
#define ST_COMPARE(a, b, ctx) keyed_cmp((a), (b), (ctx))
#define ST_SCOPE static
#define ST_DEFINE
#include "lib/sort_template.h"

static int64
first_key_image(const SortCtx *ctx, int r)
{
	const SiftRowBuf *rb = ctx->rb;
	int			c = ctx->cols[0];

	if (rb->isnull[c][r])
		return (ctx->flags[0] & SIFT_KEY_NULLS_FIRST) ? PG_INT64_MIN : PG_INT64_MAX;
	return (ctx->flags[0] & SIFT_KEY_DESC) ? ~rb->i[c][r] : rb->i[c][r];
}

void
sift_rowbuf_sort_perm(const SiftRowBuf *rb, const SiftPartSpec *spec, int *perm)
{
	SortCtx		ctx = {rb, spec->sort_cols, spec->sort_flags, spec->nsort};

	if (ctx.ncols > 0 && rb->kinds[ctx.cols[0]] == SIFT_CELL_INT)
	{
		/* check-memory: allow bounded by working SiftRowBuf cap */
		KeyedRow   *keyed = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(rb->n, 1) * sizeof(KeyedRow));

		for (int r = 0; r < rb->n; r++)
			keyed[r] = (KeyedRow) {first_key_image(&ctx, r), r};
		sort_keyed(keyed, rb->n, &ctx);
		for (int r = 0; r < rb->n; r++)
			perm[r] = keyed[r].row;
		pfree(keyed);
		return;
	}
	for (int r = 0; r < rb->n; r++)
		perm[r] = r;
	qsort_arg(perm, rb->n, sizeof(int), row_cmp, &ctx);
}

bool
sift_rowbuf_sort(SiftRowBuf *rb, const SiftPartSpec *spec)
{
	SortCtx		ctx = {rb, spec->sort_cols, spec->sort_flags, spec->nsort};
	int		   *perm;

	if (rows_ordered(rb, &ctx))
		return false;
	perm = palloc(Max(rb->n, 1) * sizeof(int));
	sift_rowbuf_sort_perm(rb, spec, perm);
	sift_rowbuf_permute(rb, perm);
	pfree(perm);
	return true;
}
