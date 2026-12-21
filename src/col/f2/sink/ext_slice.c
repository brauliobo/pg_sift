/*
 * col/f2/sink/ext_slice.c - the columns and masks of a slice of a granule or a slab of an index pull (ext.c): the cells decoded from the cursors of the granule or taken from the rows of the slab,
 * the cells and keys the column deltas of the snapshot changed written over them, and the payload of an exception a consumer asks of a row.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/vexpr/str.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/sink/ext_int.h"
#include "col/granule/granule.h"

/* the `->>` text of a boolean of a bool leaf */
static SiftStrView
sift_f2_pull_bool_text(int64 b)
{
	return b != 0 ? sift_vstr_make("true", 4) : sift_vstr_make("false", 5);
}

/* Element j of the data of a vector of the type holds the cell (as the `->>` text of a boolean with bools), the value of a null cell left zero; a type no cell is held in makes the granule unholdable */
void
sift_f2_pull_put_cell(SiftF2Pull *p, SiftVecType type, void *data, uint32 j, const SiftCell *c, bool bools)
{
	const int64 i = c->isnull ? 0 : c->i;

	switch (type)
	{
		case SVEC_BOOL:
			((uint8 *) data)[j] = i != 0;
			break;
		case SVEC_I32:
			((int32 *) data)[j] = (int32) i;
			break;
		case SVEC_I64:
		case SVEC_NUM64:
			((int64 *) data)[j] = i;
			break;
		case SVEC_F64:
			((double *) data)[j] = c->isnull ? 0 : c->f;
			break;
		case SVEC_STRVIEW:
			((SiftStrView *) data)[j] = c->isnull ? (SiftStrView) {0} : bools ? sift_f2_pull_bool_text(i) : sift_vstr_make(c->s, c->slen);
			break;
		default:
			sift_f2_pull_unholdable(p);
	}
}

static void
put_cell(SiftF2Pull *p, int col, uint16 j, const SiftCell *c)
{
	sift_f2_pull_put_cell(p, p->vec[col].type, p->vec[col].data, j, c, p->bools[col] != NULL);
}

static const uint8 *granule_tags(SiftF2Pull *p, int i);

static void
put_patch(SiftF2Pull *p, int col, uint16 j, const SiftColDeltaPatch *pt)
{
	SiftVec    *v = &p->vec[col];
	const bool	isnull = (pt->flags & SIFT_CDCOL_IS_NULL) != 0;
	const uint8 tag = (pt->flags & SIFT_CDCOL_HAS_TAG) != 0 ? pt->tag : 0;

	if (p->spec.col[col].jtype)
	{
		(void) granule_tags(p, col);
		p->xtag[col][(uint32) p->slice_off + j] = tag;
		v->valid[j >> 6] = isnull ? v->valid[j >> 6] & ~(UINT64CONST(1) << (j & 63)) : v->valid[j >> 6] | (UINT64CONST(1) << (j & 63));
		return;
	}
	sift_f2_pull_put_nan(p, col, j, isnull, tag);
	if (tag != 0 && tag != SIFT_COLTAG_JNULL && !(p->nan[col] != NULL && tag == SIFT_COLTAG_UNSURE))
		sift_f2_pull_unholdable(p);
	put_cell(p, col, j, &(SiftCell) {.isnull = isnull,.i = pt->val.i,.f = pt->val.f,.s = pt->val.s,.slen = pt->vlen});
	if (isnull)
		v->valid[j >> 6] &= ~(UINT64CONST(1) << (j & 63));
	else
		v->valid[j >> 6] |= UINT64CONST(1) << (j & 63);
}

/* the validity of the cells of column i in a bitmap of the pull, which a patch may write */
static void
own_valid(SiftF2Pull *p, int i, uint16 cnt)
{
	SiftVec    *v = &p->vec[i];

	if (v->all_valid)
		memset(p->valid[i], 0xff, SIFT_VEC_WORDS * sizeof(uint64));
	else
		memcpy(p->valid[i], v->valid, ((cnt + 63) / 64) * sizeof(uint64));
	v->valid = p->valid[i];
	v->all_valid = false;
}

typedef struct PullGroupColCtx
{
	SiftF2Pull *p;
	int			col;
	uint16		leaf;
	uint16		j;
	uint16		cnt;
} PullGroupColCtx;

static void
patch_col_group_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *arg)
{
	PullGroupColCtx *c = arg;
	SiftVec    *v = &c->p->vec[c->col];
	SiftColDeltaPatch sp;

	(void) elem_count;
	if (is_elem || elem_idx != 0 || leaf_idx != c->leaf)
		return;
	sp = sift_cdcol_patch_from_cell(c->j, (int16) (leaf_idx + 1), kind, cell);
	if (v->all_valid || v->valid != c->p->valid[c->col])
		own_valid(c->p, c->col, c->cnt);
	put_patch(c->p, c->col, c->j, &sp);
}

/* the cells of the rows [off, off + cnt) of column i that the column deltas the snapshot sees changed, over the cells the granule holds; a cell the vector cannot hold is the consumer's */
static void
patch_col(SiftF2Pull *p, int i, uint16 off, uint16 cnt)
{
	SiftVec    *v = &p->vec[i];
	SiftColDeltaPatchIter it;

	sift_col_delta_patches_all(&it, p->gm);
	for (const SiftColDeltaPatch *pt; (pt = sift_col_delta_patch_next(&it)) != NULL;)
	{
		if ((pt->flags & SIFT_CDCOL_GROUP_REPLACE) == 0 || pt->row_ordinal < off || pt->row_ordinal >= off + cnt)
			continue;
		PullGroupColCtx ctx = {.p = p,.col = i,.leaf = (uint16) p->spec.col[i].leaf,.j = pt->row_ordinal - off,.cnt = cnt};

		sift_cdi_walk_group(pt, patch_col_group_cb, &ctx);
	}
	sift_col_delta_patches_of(&it, p->gm, (int16) (p->spec.col[i].leaf + 1));
	for (const SiftColDeltaPatch *pt; (pt = sift_col_delta_patch_next(&it)) != NULL;)
	{
		if ((pt->flags & SIFT_CDCOL_GROUP_REPLACE) != 0 || pt->row_ordinal < off || pt->row_ordinal >= off + cnt)
			continue;
		if (v->all_valid || v->valid != p->valid[i])
			own_valid(p, i, cnt);
		put_patch(p, i, pt->row_ordinal - off, pt);
	}
}

static void
fill_slab_col(SiftF2Pull *p, int i, uint16 off, uint16 cnt)
{
	const int	c = p->spec.col[i].leaf;
	SiftVec    *v = &p->vec[i];
	bool		nulls = false;

	memset(p->valid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
	sift_f2_pull_nan_reset(p, i);
	for (uint16 j = 0; j < cnt; j++)
	{
		const SiftCell cell = sift_rowbuf_cell(p->rb, c, off + j);

		if (p->spec.col[i].jtype)
		{
			bool		ok;

			((SiftStrView *) v->data)[j] = sift_f2_pull_jtype_view(cell.tag, cell.isnull, p->spec.col[i].jbase, &ok);
			p->valid[i][j >> 6] |= (uint64) ok << (j & 63);
			nulls |= !ok;
			continue;
		}
		p->valid[i][j >> 6] |= (uint64) !cell.isnull << (j & 63);
		nulls |= cell.isnull;
		put_cell(p, i, j, &cell);
		sift_f2_pull_put_nan(p, i, j, cell.isnull, cell.tag);
	}
	v->valid = nulls ? p->valid[i] : NULL;
	v->all_valid = !nulls;
	v->len = cnt;
	v->dense = true;
	v->sel = NULL;
}

static void
fill_slab_mask(SiftF2Pull *p, int m, uint16 off, uint16 cnt)
{
	const int	c = p->spec.mask[m].leaf;

	memset(p->mbits[m], 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint16 j = 0; j < cnt; j++)
		p->mbits[m][j >> 6] |= (uint64) sift_key_row_present(p->rb->isnull[c][off + j], p->rb->tag != NULL && p->rb->tag[c] != NULL ? p->rb->tag[c][off + j] : 0) << (j & 63);
}

static void
fill_granule_mask(SiftF2Pull *p, int m, uint16 off, uint16 cnt)
{
	SiftMaskState st;

	if (!p->mcur_on[m])
	{
		MemoryContext old = MemoryContextSwitchTo(p->gcx);

		sift_vec_cursor_open_key_present(&p->gv, p->spec.mask[m].leaf, &p->mcur[m]);
		MemoryContextSwitchTo(old);
		p->mcur_on[m] = true;
	}
	st = sift_vec_cursor_key_present(&p->mcur[m], off, cnt, p->mbits[m]);
	if (st == SIFT_MASK_BITS)
		return;
	memset(p->mbits[m], st == SIFT_MASK_ALL_ONE ? 0xff : 0, SIFT_VEC_WORDS * sizeof(uint64));
}

typedef struct PatchMaskGroupCtx
{
	int			leaf;
	uint64	   *bits;
	uint64		bit;
} PatchMaskGroupCtx;

static void
patch_mask_group_cb(uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *arg)
{
	PatchMaskGroupCtx *c = arg;

	(void) kind;
	(void) elem_count;
	if (is_elem || elem_idx != 0 || (int) leaf_idx != c->leaf)
		return;
	if (sift_key_row_present(cell->isnull, cell->tag))
		c->bits[0] |= c->bit;
	else
		c->bits[0] &= ~c->bit;
}

/* the rows of the slice whose key a column delta of the snapshot adds or removes, over what the granule says of it */
static void
patch_mask(SiftF2Pull *p, int m, uint16 off, uint16 cnt)
{
	SiftColDeltaPatchIter it;
	const int	leaf = p->spec.mask[m].leaf;

	sift_col_delta_patches_of(&it, p->gm, (int16) (leaf + 1));
	for (const SiftColDeltaPatch *pt; (pt = sift_col_delta_patch_next(&it)) != NULL;)
	{
		uint16		j;
		uint64		bit;

		if ((pt->flags & SIFT_CDCOL_GROUP_REPLACE) != 0 || pt->row_ordinal < off || pt->row_ordinal >= off + cnt)
			continue;
		j = pt->row_ordinal - off;
		bit = UINT64CONST(1) << (j & 63);
		if (sift_key_row_present((pt->flags & SIFT_CDCOL_IS_NULL) != 0, (pt->flags & SIFT_CDCOL_HAS_TAG) != 0 ? pt->tag : 0))
			p->mbits[m][j >> 6] |= bit;
		else
			p->mbits[m][j >> 6] &= ~bit;
	}
	sift_col_delta_patches_all(&it, p->gm);
	for (const SiftColDeltaPatch *pt; (pt = sift_col_delta_patch_next(&it)) != NULL;)
	{
		uint16		j;
		PatchMaskGroupCtx ctx;

		if ((pt->flags & SIFT_CDCOL_GROUP_REPLACE) == 0 || pt->row_ordinal < off || pt->row_ordinal >= off + cnt)
			continue;
		j = pt->row_ordinal - off;
		ctx = (PatchMaskGroupCtx) {
			.leaf = leaf,
			.bits = &p->mbits[m][j >> 6],
			.bit = UINT64CONST(1) << (j & 63),
		};
		sift_cdi_walk_group(pt, patch_mask_group_cb, &ctx);
	}
}

/* the JSON type or the kind of value each row of the granule holds of the leaf of column i, read once a granule, in its context */
static const uint8 *
granule_tags(SiftF2Pull *p, int i)
{
	if (p->xtag[i] == NULL)
	{
		p->xtag[i] = MemoryContextAlloc(p->gcx, Max(p->n, 1));
		sift_granule_tags(&p->gv, p->spec.col[i].leaf, p->xtag[i]);
	}
	return p->xtag[i];
}

/* the NaN cells of the rows [off, off + cnt) of numeric column i of the granule: its null cells tagged SIFT_COLTAG_UNSURE */
static void
granule_nans(SiftF2Pull *p, int i, uint16 off, uint16 cnt)
{
	const SiftVec *v = &p->vec[i];

	sift_f2_pull_nan_reset(p, i);
	if (p->nan[i] == NULL || v->all_valid)
		return;
	for (uint16 j = 0; j < cnt; j++)
		if (!((v->valid[j >> 6] >> (j & 63)) & 1))
			sift_f2_pull_put_nan(p, i, j, true, granule_tags(p, i)[off + j]);
}

/* the rows [off, off + cnt) of column i of the granule: a text column of a bool leaf is decoded as its booleans, which make its texts */
static void
decode_col(SiftF2Pull *p, int i, uint16 off, uint16 cnt, const SiftVariantExcStream **exc)
{
	SiftVec    *v = &p->vec[i];
	SiftVec		b = *v;

	if (p->spec.col[i].jtype)
	{
		b.type = sift_f2_pull_jtype_raw(p, p->spec.col[i].leaf);
		sift_vec_cursor_decode(&p->cur[i], off, cnt, &b, exc);
		v->valid = b.valid;
		v->all_valid = b.all_valid;
		*exc = NULL;
		return;
	}
	if (p->bools[i] == NULL)
	{
		sift_vec_cursor_decode(&p->cur[i], off, cnt, v, exc);
		p->cur[i].dict.gcx_gen = p->gcx_gen;
		return;
	}
	b.type = SVEC_I64;
	b.data = p->bools[i];
	sift_vec_cursor_decode(&p->cur[i], off, cnt, &b, exc);
	for (uint16 j = 0; j < cnt; j++)
		((SiftStrView *) v->data)[j] = b.all_valid || ((b.valid[j >> 6] >> (j & 63)) & 1) ? sift_f2_pull_bool_text(p->bools[i][j]) : (SiftStrView) {0};
	memset((SiftStrView *) v->data + cnt, 0, SIFT_VEC_PAD);
	b.type = v->type;
	b.data = v->data;
	*v = b;
}

void
sift_f2_pull_index_fill_slice(SiftF2Pull *p, uint16 off, uint16 cnt)
{
	for (int i = 0; i < p->spec.ncols; i++)
	{
		if (p->is_slab)
			fill_slab_col(p, i, off, cnt);
		else
		{
			const SiftVariantExcStream *exc = NULL;

			p->vec[i].valid = p->valid[i];
			if (!p->cur_on[i])
			{
				MemoryContext old = MemoryContextSwitchTo(p->gcx);
				const SiftVecType ct = p->spec.col[i].jtype ? sift_f2_pull_jtype_raw(p, p->spec.col[i].leaf) : p->bools[i] != NULL ? SVEC_I64 : p->vec[i].type;

				sift_vec_cursor_open(&p->gv, p->spec.col[i].leaf, ct, &p->cur[i]);
				MemoryContextSwitchTo(old);
				p->cur_on[i] = true;
			}
			decode_col(p, i, off, cnt, &exc);
			if (exc != NULL)
				sift_f2_pull_unholdable(p);
			granule_nans(p, i, off, cnt);
			patch_col(p, i, off, cnt);
			if (p->spec.col[i].jtype)
				sift_f2_pull_fill_jtype(p, i, granule_tags(p, i), off, cnt);
		}
	}
	for (int m = 0; m < p->spec.nmasks; m++)
	{
		if (p->is_slab)
			fill_slab_mask(p, m, off, cnt);
		else
		{
			fill_granule_mask(p, m, off, cnt);
			patch_mask(p, m, off, cnt);
		}
		p->masks[m] = (SiftVexprMaskIn) {.bits = p->mbits[m],.valid = NULL};
	}
}

static bool
sift_f2_pull_holds_payload(uint8 tag)
{
	return tag >= SIFT_COLTAG_STRING && tag <= SIFT_COLTAG_ARRAY;
}

const char *
sift_f2_pull_index_payload(SiftF2Pull *p, int i, uint32 at, uint32 *len)
{
	const int	c = p->spec.col[i].leaf;
	MemoryContext old;
	const char *pay;

	if (p->is_slab)
	{
		if (p->rb->tag == NULL || p->rb->tag[c] == NULL || p->rb->xpay[c] == NULL || !sift_f2_pull_holds_payload(p->rb->tag[c][at]))
			return NULL;
		*len = p->rb->xplen[c][at];
		return p->rb->xpay[c][at];
	}
	old = MemoryContextSwitchTo(p->gcx);
	pay = sift_f2_pull_holds_payload(granule_tags(p, i)[at]) ? sift_granule_exc_payload(&p->gv, c, (int) at, len) : NULL;
	MemoryContextSwitchTo(old);
	return pay;
}
