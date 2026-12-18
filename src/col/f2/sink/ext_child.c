/*
 * col/f2/sink/ext_child.c - element-column decoding for a Format 2 pull (col/f2/sink/ext_int.h): dictionary codes (SVEC_DICT32) when the granule chunk is a clean dictionary without overflow or
 * column-delta patches, falling back per-granule to vector decoding (SVEC_STRVIEW) so overflow parent rows are poisoned for heap evaluation without disabling SIMD on clean granules.
 */
/* check-memory: allow-allocs arrays follow the elements of one granule */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/l0/slab.h"
#include "col/f2/sink/ext_int.h"
#include "col/granule/granule.h"
#include "table/f2/col_delta/col_delta.h"

/*
 * An element column held as a dictionary in this granule: its codes, whole, and the dictionary they name; false when the chunk is not a clean dictionary (missing, has variant overflow that must
 * poison its parent rows, or has a column-delta patch on this leaf).
 */
static bool
decode_child_codes(SiftF2Pull *p, int g, int c)
{
	PullGroup  *gr = &p->grp[g];
	const int	leaf = p->spec.group[g].child[c].leaf;
	const uint32 n = gr->n_elems;
	uint32	   *codes;
	bool	   *isnull;
	SiftGranuleDict *dict;

	if (leaf < 0 || leaf + 1 >= p->gv.hdr->nchunks ||
		(p->gv.hdr->chunks[leaf + 1].flags & SIFT_CHUNK_HAS_OVERFLOW) != 0)
		return false;
	if (p->gm != NULL)
	{
		SiftColDeltaPatchIter it;

		sift_col_delta_patches_of(&it, p->gm, (int16) (leaf + 1));
		if (sift_col_delta_patch_next(&it) != NULL)
			return false;
	}
	uint32		run_elems = 0;

	if (!gr->every_elem)
		for (int k = 0; k < gr->nruns; k++)
			run_elems += gr->runs[k][1] - gr->runs[k][0];
	codes = MemoryContextAllocAligned(p->gcx, Max((Size) n * sizeof(uint32), 1) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	dict = palloc(sizeof(SiftGranuleDict));
	if (!gr->every_elem && run_elems * 2 < n)
	{
		uint64	   *valid = palloc0(((n + 63) / 64 + 1) * sizeof(uint64));

		if (!sift_granule_str_codes_runs(&p->gv, leaf, gr->runs, gr->nruns, codes, valid, dict))
			return false;
		dict->gcx_gen = p->gcx_gen;
		gr->child_valid[c] = valid;
		gr->child_data[c] = codes;
		gr->child_dict[c] = dict;
		gr->child_type[c] = SVEC_DICT32;
		p->stats.child_dict_sparse++;
		return true;
	}
	isnull = palloc(Max(n, 1));
	if (!sift_granule_str_codes(&p->gv, leaf, codes, isnull, dict))
		return false;
	dict->gcx_gen = p->gcx_gen;
	gr->child_valid[c] = palloc0(((n + 63) / 64 + 1) * sizeof(uint64));
	for (uint32 e = 0; e < n; e++)
		gr->child_valid[c][e >> 6] |= (uint64) !isnull[e] << (e & 63);
	gr->child_data[c] = codes;
	gr->child_dict[c] = dict;
	gr->child_type[c] = SVEC_DICT32;
	return true;
}

/* the rows of the granule whose array holds an element the exceptions of its column name: the consumer reads those from the heap, the others from the leaves */
static void
poison_parents(SiftF2Pull *p, const PullGroup *gr, const SiftVariantExcStream *exc)
{
	uint32		r = 0;

	for (uint32 w = 0; w < (gr->n_elems + 63) / 64; w++)
		for (uint64 bits = exc->exc_mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 e = w * 64 + (uint32) __builtin_ctzll(bits);

			while (r + 1 < gr->lay.n_parents && gr->lay.offsets[r + 1] <= e)
				r++;
			p->poison[r >> 6] |= UINT64CONST(1) << (r & 63);
		}
}

/* an element column decoded batch by batch into whole-granule arrays of the cells of its type, for the elements of the runs of the group: the others are zero and not valid */
static void
decode_child_vec(SiftF2Pull *p, int g, int c, SiftVecType type)
{
	PullGroup  *gr = &p->grp[g];
	const Size	es = sift_vec_cell_size(type);
	SiftVec		tmp = {.type = type,.scale = p->spec.group[g].child[c].scale};
	uint64		tv[SIFT_VEC_WORDS];

	tmp.data = palloc_aligned(SIFT_VEC_LEN * es + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	tmp.valid = tv;
	gr->child_data[c] = palloc_aligned(Max((Size) gr->n_elems * es, 1) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	gr->child_valid[c] = palloc0(((gr->n_elems + 63) / 64 + 1) * sizeof(uint64));
	gr->child_type[c] = type;
	if (gr->nruns > 0)
		sift_vec_cursor_open(&p->gv, p->spec.group[g].child[c].leaf, type, &p->child_cur[p->nchild_cur++]);
	for (int k = 0; k < gr->nruns; k++)
		for (uint32 at = gr->runs[k][0]; at < gr->runs[k][1]; at += SIFT_VEC_LEN)
		{
			const uint16 cnt = (uint16) Min(SIFT_VEC_LEN, gr->runs[k][1] - at);
			const SiftVariantExcStream *exc = NULL;

			sift_vec_cursor_decode(&p->child_cur[p->nchild_cur - 1], at, cnt, &tmp, &exc);
			if (exc != NULL && k == 0 && at == gr->runs[0][0])
				poison_parents(p, gr, exc);
			memcpy((char *) gr->child_data[c] + (Size) at * es, tmp.data, (Size) cnt * es);
			for (uint16 i = 0; i < cnt; i++)
				if (tmp.all_valid || ((tv[i >> 6] >> (i & 63)) & 1))
					gr->child_valid[c][(at + i) >> 6] |= UINT64CONST(1) << ((at + i) & 63);
		}
	sift_f2_pull_child_ints(p, g, c);
}

void
sift_f2_pull_child_ints(SiftF2Pull *p, int g, int c)
{
	const SiftF2PullCol *pc = &p->spec.group[g].child[c];
	PullGroup  *gr = &p->grp[g];

	if (pc->int_bits > 0)
		gr->child_type[c] = SVEC_I64;
	if (pc->int_bits > 0 || pc->null_raises)
		sift_unnest_int_cells(&gr->lay, pc->int_bits, pc->null_raises, gr->child_data[c], gr->child_valid[c], p->poison);
}

/* the value column of the leaf of the kind column c, decoded before it: what is not a value is a JSON null where the chunk keeps that kind, else missing */
static void
decode_child_kinds(SiftF2Pull *p, int g, int c)
{
	PullGroup  *gr = &p->grp[g];
	const SiftF2PullGroup *sg = &p->spec.group[g];
	const uint32 n = gr->n_elems;
	const int	leaf = sg->child[c].leaf;
	int64	   *kind = palloc_aligned(Max((Size) n * sizeof(int64), 1) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	uint8	   *tag = palloc(Max(n, 1));
	const uint64 *value = NULL;

	for (int v = 0; v < c; v++)
		if (sg->child[v].leaf == leaf && !sg->child[v].kind)
			value = gr->child_valid[v];
	SIFT_INVARIANT(value != NULL, "the column of the values of an element leaf precedes its kinds");
	sift_granule_tags(&p->gv, leaf, tag);
	for (uint32 e = 0; e < n; e++)
		kind[e] = ((value[e >> 6] >> (e & 63)) & 1) ? SIFT_ELEM_KIND_VALUE : tag[e] == SIFT_COLTAG_JNULL ? SIFT_ELEM_KIND_JNULL : SIFT_ELEM_KIND_ABSENT;
	gr->child_data[c] = kind;
	gr->child_valid[c] = palloc_aligned(((n + 63) / 64 + 1) * sizeof(uint64), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	memset(gr->child_valid[c], 0xff, ((n + 63) / 64) * sizeof(uint64));
	gr->child_type[c] = SVEC_I64;
}

/* element column c with no element, of the type it has when the granule holds some */
static void
empty_child(SiftF2Pull *p, int g, int c)
{
	const SiftF2PullCol *pc = &p->spec.group[g].child[c];
	PullGroup  *gr = &p->grp[g];

	gr->child_dict[c] = NULL;
	gr->child_type[c] = pc->kind || pc->int_bits > 0 ? SVEC_I64 : pc->type == SVEC_DICT32 ? SVEC_STRVIEW : pc->type;
	gr->child_data[c] = MemoryContextAllocAligned(p->gcx, SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	gr->child_valid[c] = MemoryContextAllocZero(p->gcx, sizeof(uint64));
}

void
sift_f2_pull_empty_children(SiftF2Pull *p, int g)
{
	for (int c = 0; c < p->spec.group[g].nchild; c++)
		empty_child(p, g, c);
}

void
sift_f2_pull_decode_children(SiftF2Pull *p, int g)
{
	PullGroup  *gr = &p->grp[g];
	const SiftF2PullGroup *sg = &p->spec.group[g];

	for (int c = 0; c < sg->nchild; c++)
	{
		const bool	dict = sg->child[c].type == SVEC_DICT32;

		gr->child_dict[c] = NULL;
		if (gr->n_elems == 0)
			empty_child(p, g, c);
		else if (sg->child[c].kind)
			decode_child_kinds(p, g, c);
		else if (dict && decode_child_codes(p, g, c))
			p->stats.child_dict_granules++;
		else
		{
			decode_child_vec(p, g, c, dict ? SVEC_STRVIEW : sg->child[c].type);
			p->stats.child_str_granules += dict;
		}
	}
}

void
sift_f2_pull_decode_groups(SiftF2Pull *p)
{
	int			nc = 0;

	for (int g = 0; g < p->spec.ngroups; g++)
		if (p->grp[g].has_layout && !p->spec.group[g].image && p->grp[g].n_elems > 0 && p->grp[g].nruns > 0)
			for (int c = 0; c < p->spec.group[g].nchild; c++)
				p->chunks[nc++] = p->spec.group[g].child[c].leaf + 1;
	if (nc > 0)
		sift_lazy_granule_load(p->index, &p->lg, p->chunks, nc);
	for (int g = 0; g < p->spec.ngroups; g++)
	{
		PullGroup  *gr = &p->grp[g];
		const SiftF2PullGroup *sg = &p->spec.group[g];

		if (gr->has_layout && !sg->image && gr->n_elems > 0 && gr->nruns == 0 && sg->nchild > 0)
		{
			p->stats.child_streams_skipped++;
			gr->lay = (SiftArrayLayout) {.n_parents = p->n,.offsets = palloc0((p->n + 1) * sizeof(uint32)),.n_elems = 0};
			gr->n_elems = 0;
			sift_f2_pull_empty_children(p, g);
		}
		else
		{
			p->stats.child_chunks += gr->n_elems > 0 ? sg->nchild : 0;
			if (gr->has_layout && !sg->image)
				sift_f2_pull_decode_children(p, g);
		}
	}
}

bool
sift_f2_pull_read_slab(SiftF2Pull *p, const SiftF2Rel *f, BlockNumber **pages, int *npages)
{
	bool	   *want = palloc0(Max(f->ncols, 1) * sizeof(bool));
	bool		href;

	for (int i = 0; i < p->spec.ncols; i++)
		want[p->spec.col[i].leaf] = true;
	for (int m = 0; m < p->spec.nmasks; m++)
		want[p->spec.mask[m].leaf] = true;
	href = sift_l0_slab_read_cols(p->index, p->e->part_id, p->l0_head, p->rb, &f->spec, p->snap, want, pages, npages);
	pfree(want);
	return href;
}
