/*
 * agg/pipe_payload.c - batch allocation, payload gathering, and pair-batch helpers for SiftAggPipe.
 */
/* check-memory: allow-allocs every array here follows the slots of one statement, not the rows of the table */
#include "postgres.h"
#include <stdalign.h>

#include "agg/gather.h"
#include "agg/pipe_int.h"

static char *
vec_buffer(MemoryContext cx, SiftVecType t)
{
	return MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sift_gather_width(t) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
}

/* a batch that owns the slots from own_from on */
SiftAggPipeBatch *
sift_agg_pipe_batch_new(SiftAggPipe *p, int own_from)
{
	SiftAggPipeBatch *b = MemoryContextAllocAligned(p->cx, sizeof(SiftAggPipeBatch), alignof(SiftAggPipeBatch), MCXT_ALLOC_ZERO);

	b->vec = MemoryContextAllocZero(p->cx, p->nslots * sizeof(SiftVec));
	b->valid = MemoryContextAllocZero(p->cx, (size_t) p->nslots * SIFT_VEC_WORDS * sizeof(uint64));
	b->nan = MemoryContextAllocZero(p->cx, (size_t) p->nslots * SIFT_VEC_WORDS * sizeof(uint64));
	b->data = MemoryContextAllocZero(p->cx, p->nslots * sizeof(char *));
	for (int s = own_from; s < p->nslots; s++)
		b->data[s] = vec_buffer(p->cx, p->type[s]);
	b->bs = &b->own;
	return b;
}

/* the batch of level l: level 0 borrows the fact vectors, the others own every slot they can hold */
SiftAggPipeBatch *
sift_agg_pipe_level_of(SiftAggPipe *p, int l)
{
	if (p->lvl[l] == NULL)
		p->lvl[l] = sift_agg_pipe_batch_new(p, l == 0 ? p->nfact : 0);
	return p->lvl[l];
}

/* the payload columns of dimension d for the rows b holds, from the rows of its table dim that dim_row names (0: none, a NULL) */
void
sift_agg_pipe_gather_payload(SiftAggPipe *p, int d, const SiftStarDim *dim, SiftAggPipeBatch *b, const uint32 *dim_row, uint32 n)
{
	for (int c = 0; c < p->spec->ext->dim[d].npay; c++)
	{
		const int	s = p->pay_slot[d] + c;
		uint64	   *valid = b->valid + (size_t) s * SIFT_VEC_WORDS;

		SiftVec		vec = {.data = b->data[s],.valid = valid,.len = (uint16) n,.all_valid = false,.dense = true,.type = p->type[s]};

		if (p->type[s] == SVEC_STRVIEW)
			sift_star_gather_str(dim, c, dim_row, (uint16) n, (SiftStrView *) b->data[s], valid);
		else if (p->type[s] == SVEC_DATUM && dim->shape.pcls[c] == SSC_STR)
			sift_star_gather_datum(dim, c, dim_row, (uint16) n, (uint64 *) b->data[s], valid);
		else
			sift_star_gather_bits(dim, c, dim_row, (uint16) n, (uint64 *) b->data[s], valid);
		if (p->type[s] == SVEC_DATUM)
		{
			vec.typid = p->spec->ext->dim[d].ptype[c];
			vec.typlen = p->typlen[s];
			vec.typbyval = p->typbyval[s];
		}
		b->vec[s] = vec;
	}
}

/* null-fill the payload columns of dimension d when surviving rows carry no matched dimension row */
void
sift_agg_pipe_null_payload(SiftAggPipe *p, int d, const SiftStarDim *dim, SiftAggPipeBatch *b, uint32 n)
{
	if (p->spec->ext->dim[d].npay == 0)
		return;
	memset(p->dim_row, 0, n * sizeof(uint32));
	sift_agg_pipe_gather_payload(p, d, dim, b, p->dim_row, n);
}

/* nb holds the m pairs of the rows idx[i] of b: the slots before own follow their row, the mask has them all */
void
sift_agg_pipe_pairs_of(const SiftAggPipe *p, SiftAggPipeBatch *nb, const SiftAggPipeBatch *b, int own, const uint32 *idx, uint32 m)
{
	for (int s = 0; s < own; s++)
		if (b->vec[s].data != NULL)
		{
			sift_vec_gather(&nb->vec[s], nb->valid + (size_t) s * SIFT_VEC_WORDS, nb->data[s], &b->vec[s], idx, m);
			sift_vec_gather_nan(&nb->vec[s], nb->nan + (size_t) s * SIFT_VEC_WORDS, &b->vec[s], idx, m);
		}
	memset(nb->own.mask, 0, sizeof(nb->own.mask));
	for (uint32 i = 0; i < m; i++)
	{
		nb->own.mask[i >> 6] |= UINT64CONST(1) << (i & 63);
		if (p->pre_mask != 0)
			nb->root_idx[i] = b == p->lvl[0] ? (uint16) idx[i] : b->root_idx[idx[i]];
	}
	nb->own.n_raw = nb->own.n_active = (uint16) m;
	nb->own.all_active = true;
	nb->own.has_sel = false;
}

/* the batch of the m pairs (idx[i], dim_row[i]) of dimension d: the columns of the fact side and the earlier dimensions follow their row of b, the payload of d is that of its row (0: NULL) */
SiftAggPipeBatch *
sift_agg_pipe_pairs_batch(SiftAggPipe *p, int d, const SiftAggPipeBatch *b, const uint32 *idx, const uint32 *dim_row, uint32 m)
{
	SiftAggPipeBatch *nb = sift_agg_pipe_level_of(p, d + 1);

	sift_agg_pipe_pairs_of(p, nb, b, p->pay_slot[d], idx, m);
	sift_agg_pipe_gather_payload(p, d, p->dim[d], nb, dim_row, m);
	return nb;
}
