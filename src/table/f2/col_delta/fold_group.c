#include "postgres.h"

#include "col/f2/col_delta/idx.h"
#include "table/f2/col_delta/fold_store.h"

typedef struct FoldGroupCtx
{
	SiftRowBuf *rb;
	const SiftColDeltaPatch *p;
	uint32		elem_off;
	uint32		elem_total;
	uint32		elem_old_cnt;
	uint32		elem_new_cnt;
	uint32		elem_old_total;
	int16		resized_pcol;
	int64		resized_delta;
} FoldGroupCtx;

static void
fold_resize_elem_col(SiftRowBuf *rb, uint16 leaf_idx, uint32 off, uint32 old_cnt, uint32 new_cnt, uint32 total)
{
	uint32		new_total = total - old_cnt + new_cnt;
	bool		is_str = rb->kinds[leaf_idx] != SIFT_CELL_INT && rb->kinds[leaf_idx] != SIFT_CELL_F8;

	if (rb->isnull[leaf_idx] != NULL || new_total > 0)
		rb->isnull[leaf_idx] = sift_cdi_resize_elem_arr(rb->isnull[leaf_idx], sizeof(bool), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->tag != NULL && (rb->tag[leaf_idx] != NULL || new_total > 0))
		rb->tag[leaf_idx] = sift_cdi_resize_elem_arr(rb->tag[leaf_idx], sizeof(uint8), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->kinds[leaf_idx] == SIFT_CELL_INT && (rb->i[leaf_idx] != NULL || new_total > 0))
		rb->i[leaf_idx] = sift_cdi_resize_elem_arr(rb->i[leaf_idx], sizeof(int64), off, old_cnt, new_cnt, total, rb->cx);
	else if (rb->kinds[leaf_idx] == SIFT_CELL_F8 && (rb->f[leaf_idx] != NULL || new_total > 0))
		rb->f[leaf_idx] = sift_cdi_resize_elem_arr(rb->f[leaf_idx], sizeof(double), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->s[leaf_idx] != NULL || (is_str && new_total > 0))
		rb->s[leaf_idx] = sift_cdi_resize_elem_arr(rb->s[leaf_idx], sizeof(char *), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->slen[leaf_idx] != NULL || (is_str && new_total > 0))
		rb->slen[leaf_idx] = sift_cdi_resize_elem_arr(rb->slen[leaf_idx], sizeof(uint32), off, old_cnt, new_cnt, total, rb->cx);
	if (rb->xpay != NULL && rb->xpay[leaf_idx] != NULL)
	{
		rb->xpay[leaf_idx] = sift_cdi_resize_elem_arr(rb->xpay[leaf_idx], sizeof(char *), off, old_cnt, new_cnt, total, rb->cx);
		rb->xplen[leaf_idx] = sift_cdi_resize_elem_arr(rb->xplen[leaf_idx], sizeof(uint32), off, old_cnt, new_cnt, total, rb->cx);
	}
	rb->nelem[leaf_idx] = new_total;
	rb->ecap[leaf_idx] = new_total;
}

static void
fold_put_xpay(SiftRowBuf *rb, uint16 leaf_idx, int r, int cap, const SiftCell *cell)
{
	if (cell->xp != NULL)
	{
		char	   *copy;

		if (rb->xpay == NULL)
		{
			rb->xpay = MemoryContextAllocZero(rb->cx, rb->ncols * sizeof(char **));
			rb->xplen = MemoryContextAllocZero(rb->cx, rb->ncols * sizeof(uint32 *));
		}
		if (rb->xpay[leaf_idx] == NULL)
		{
			rb->xpay[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(cap, 1) * sizeof(char *));
			rb->xplen[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(cap, 1) * sizeof(uint32));
		}
		copy = MemoryContextAlloc(rb->cx, Max(cell->xplen, 1));
		if (cell->xplen > 0)
			memcpy(copy, cell->xp, cell->xplen);
		rb->xpay[leaf_idx][r] = copy;
		rb->xplen[leaf_idx][r] = cell->xplen;
	}
	else if (rb->xpay != NULL && rb->xpay[leaf_idx] != NULL)
	{
		rb->xpay[leaf_idx][r] = NULL;
		rb->xplen[leaf_idx][r] = 0;
	}
}

static void
fold_finish_resized_pcol(FoldGroupCtx *g)
{
	SiftRowBuf *rb = g->rb;
	uint32	   *es;
	uint32		new_total;

	if (g->resized_pcol < 0 || g->resized_delta == 0)
		return;
	es = rb->estart[g->resized_pcol];
	new_total = g->elem_old_total - g->elem_old_cnt + g->elem_new_cnt;
	if (rb->parent != NULL)
		for (int c = 0; c < rb->ncols; c++)
			if (rb->parent[c] == g->resized_pcol && rb->nelem[c] != new_total)
			{
				fold_resize_elem_col(rb, (uint16) c,
									 g->elem_off, g->elem_old_cnt, g->elem_new_cnt,
									 g->elem_old_total);
				if (g->elem_new_cnt > 0 && rb->isnull[c] != NULL)
					memset(rb->isnull[c] + g->elem_off, 1, g->elem_new_cnt * sizeof(bool));
			}
	for (int k = (int) g->p->row_ordinal + 1; k <= rb->n; k++)
		es[k] = (uint32) ((int64) es[k] + g->resized_delta);
	rb->nelem[g->resized_pcol] = es[rb->n];
	g->resized_pcol = -1;
	g->resized_delta = 0;
}

static void
fold_group_cell_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *arg)
{
	FoldGroupCtx *g = arg;
	SiftRowBuf *rb = g->rb;
	int			r = g->p->row_ordinal;
	int			idx;
	int			cap;
	SiftColDeltaPatch sp;
	const char *old;
	uint32		oldlen;

	if (leaf_idx >= rb->ncols)
		return;
	if (is_elem)
	{
		int16		pcol = sift_rowbuf_elem_parent(rb, leaf_idx);

		if (pcol < 0)
			return;
		if (elem_idx == 0)
		{
			if (g->resized_pcol >= 0 && g->resized_pcol != pcol)
				fold_finish_resized_pcol(g);
			uint32		off = rb->estart[pcol][r];
			uint32		old_cnt = rb->estart[pcol][r + 1] - off;
			uint32		total = rb->estart[pcol][rb->n];

			g->elem_off = off;
			g->elem_total = total - old_cnt + elem_count;
			if (elem_count != old_cnt)
			{
				fold_resize_elem_col(rb, leaf_idx, off, old_cnt, elem_count, total);
				g->elem_old_cnt = old_cnt;
				g->elem_new_cnt = elem_count;
				g->elem_old_total = total;
				g->resized_pcol = pcol;
				g->resized_delta = (int64) elem_count - (int64) old_cnt;
			}
		}
		if (elem_count == 0)
			return;
		idx = (int) (g->elem_off + elem_idx);
		cap = (int) g->elem_total;
		rb->isnull[leaf_idx][idx] = cell->isnull;
		if (rb->tag != NULL && rb->tag[leaf_idx] != NULL)
			rb->tag[leaf_idx][idx] = cell->tag;
		if (kind == SIFT_CELL_INT)
			rb->i[leaf_idx][idx] = cell->isnull ? 0 : cell->i;
		else if (kind == SIFT_CELL_F8)
			rb->f[leaf_idx][idx] = cell->isnull ? 0 : cell->f;
		else
		{
			if (rb->s[leaf_idx] == NULL)
			{
				rb->s[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(cap, 1) * sizeof(char *));
				rb->slen[leaf_idx] = MemoryContextAllocZero(rb->cx, Max(cap, 1) * sizeof(uint32));
			}
			if (cell->isnull)
			{
				rb->s[leaf_idx][idx] = NULL;
				rb->slen[leaf_idx][idx] = 0;
			}
			else
			{
				char	   *copy = MemoryContextAlloc(rb->cx, Max(cell->slen, 1));

				if (cell->slen > 0)
					memcpy(copy, cell->s, cell->slen);
				rb->s[leaf_idx][idx] = copy;
				rb->slen[leaf_idx][idx] = cell->slen;
			}
		}
		fold_put_xpay(rb, leaf_idx, idx, cap, cell);
		return;
	}
	if (elem_idx != 0)
		return;
	sp = sift_cdcol_patch_from_cell(g->p->row_ordinal, (int16) (leaf_idx + 1), kind, cell);
	(void) sift_col_delta_fold_apply(rb, leaf_idx, &sp, &old, &oldlen);
	fold_put_xpay(rb, leaf_idx, r, rb->n, cell);
}

void
sift_col_delta_fold_apply_group(SiftRowBuf *rb, const SiftColDeltaPatch *p)
{
	FoldGroupCtx ctx = {.rb = rb,.p = p,.resized_pcol = -1};

	sift_cdi_walk_group(p, fold_group_cell_cb, &ctx);
	fold_finish_resized_pcol(&ctx);
}

