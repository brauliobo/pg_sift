/*
 * col/f2/sink/ext_image.c - the elements of an array the index keeps as its image alone (SiftF2PullGroup.image): the images of the head of the granule walked in place (col/arr_img.h), once
 * for the elements of each row and once to decode them into the one child column, an integer or a string view into the image. A NULL array has no element and no document; a row whose image the
 * walk does not take, or that the head holds as an exception, is poison: the consumer reads it from the heap. The images are those the column deltas the snapshot sees leave.
 */
/* check-memory: allow-allocs the layout and the elements follow the rows of one granule */
#include "postgres.h"

#include "agg/vexpr/str.h"
#include "col/arr_img.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/sink/ext_int.h"

static inline void
bit_set(uint64 *bits, uint32 i)
{
	bits[i >> 6] |= UINT64CONST(1) << (i & 63);
}

/* the elements of the image of a row as the elements [at, ...) of the child column; false when the image does not hold one of them */
static bool
put_elems(const SiftStrCell *img, SiftArrKind kind, uint32 at, int64 *ival, SiftStrView *sval, uint64 *valid)
{
	SiftArrImg	a;
	SiftArrStep step;
	const uint8 *ep = NULL;
	uint32		elen = 0;
	int64		v = 0;

	sift_arr_img_open(&a, kind, (const uint8 *) img->p, img->len);
	for (; (step = sift_arr_img_next(&a, &ep, &elen, &v)) > SIFT_ARR_END; at++)
	{
		if (step == SIFT_ARR_NULL)
			continue;
		bit_set(valid, at);
		if (kind == SIFT_ARR_TEXT)
			sval[at] = sift_vstr_make((const char *) ep, elen);
		else
			ival[at] = v;
	}
	return step == SIFT_ARR_END;
}

/* the images the column deltas the snapshot sees wrote over those of the granule, copied into the granule's memory */
static void
patch_images(const SiftF2Pull *p, int leaf, SiftStrCell *img, uint8 *tag)
{
	SiftColDeltaPatchIter it;

	sift_col_delta_patches_of(&it, p->gm, (int16) (leaf + 1));
	for (const SiftColDeltaPatch *pt; (pt = sift_col_delta_patch_next(&it)) != NULL;)
	{
		const bool	isnull = (pt->flags & SIFT_CDCOL_IS_NULL) != 0;

		tag[pt->row_ordinal] = (pt->flags & SIFT_CDCOL_HAS_TAG) != 0 ? pt->tag : 0;
		img[pt->row_ordinal] = (SiftStrCell) {.p = isnull ? NULL : memcpy(palloc(Max(pt->vlen, 1)), pt->val.s, pt->vlen),.len = pt->vlen,.isnull = isnull};
	}
}

/* the elements of each row as the header of its image says, the rows it cannot hold poison; returns them all */
static uint32
image_lengths(SiftF2Pull *p, PullGroup *gr, SiftArrKind kind, const SiftStrCell *img, const uint8 *tag, uint32 *lengths, uint32 *offsets)
{
	uint32		total = 0;

	for (uint32 r = 0; r < p->n; r++)
	{
		SiftArrImg	a;

		offsets[r] = total;
		if (tag[r] == 0 && img[r].isnull)
			continue;
		if (tag[r] != 0 || !sift_arr_img_open(&a, kind, (const uint8 *) img[r].p, img[r].len) || a.nitems > PG_UINT32_MAX - total)
		{
			bit_set(p->poison, r);
			continue;
		}
		bit_set(gr->doc_valid, r);
		lengths[r] = a.nitems;
		total += a.nitems;
	}
	offsets[p->n] = total;
	return total;
}

void
sift_f2_pull_image_elems(SiftF2Pull *p, int g, const SiftStrCell *img, const uint8 *tag)
{
	PullGroup  *gr = &p->grp[g];
	const SiftF2PullGroup *sg = &p->spec.group[g];
	const uint32 n = p->n,
				words = (n + 63) / 64;
	const bool	text = sg->image == SIFT_ARR_TEXT;
	uint32	   *lengths = palloc0((n + 1) * sizeof(uint32)),
			   *offsets = palloc((n + 1) * sizeof(uint32)),
			   *blocks = palloc((words + 1) * sizeof(uint32));
	uint32		total;
	void	   *data;
	uint64	   *valid;

	gr->doc_valid = palloc0((words + 1) * sizeof(uint64));
	total = image_lengths(p, gr, sg->image, img, tag, lengths, offsets);
	for (uint32 b = 0; b <= words; b++)
		blocks[b] = offsets[Min(b * 64, n)];
	data = palloc_aligned(Max((Size) total, 1) * (text ? sizeof(SiftStrView) : sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO | MCXT_ALLOC_HUGE);
	valid = palloc_extended((((Size) total + 63) / 64 + 1) * sizeof(uint64), MCXT_ALLOC_ZERO | MCXT_ALLOC_HUGE);
	for (uint32 r = 0; r < n; r++)
		if (((gr->doc_valid[r >> 6] >> (r & 63)) & 1) && !put_elems(&img[r], sg->image, offsets[r], data, data, valid))
			bit_set(p->poison, r);
	gr->lay = (SiftArrayLayout) {.n_parents = n,.n_elems = total,.block_elem_off = blocks,.lengths = lengths,.offsets = offsets};
	gr->has_layout = gr->every_elem = true;
	gr->nruns = 0;
	gr->n_elems = total;
	gr->child_data[0] = data;
	gr->child_valid[0] = valid;
	gr->child_type[0] = text ? SVEC_STRVIEW : SVEC_I64;
	gr->child_dict[0] = NULL;
}

void
sift_f2_pull_image_group(SiftF2Pull *p, int g)
{
	const int	leaf = p->spec.group[g].leaf;
	SiftStrCell *img = palloc(Max(p->n, 1) * sizeof(SiftStrCell));
	uint8	   *tag = palloc(Max(p->n, 1));

	sift_granule_strs(&p->gv, leaf, img);
	sift_granule_tags(&p->gv, leaf, tag);
	patch_images(p, leaf, img, tag);
	sift_f2_pull_image_elems(p, g, img, tag);
}
