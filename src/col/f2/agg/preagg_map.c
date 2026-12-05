/*
 * col/f2/agg/preagg_map.c - answering row aggregates of named map members from element cubes.
 */
/* check-memory: allow-allocs the cells and aggregate states of one granule */
#include "postgres.h"

#include "col/f2/agg/preagg_internal.h"

static bool
map_key(const SiftF2GranOffer *o, int leaf, int parent)
{
	for (int c = 0; c < o->schema->ncols; c++)
		if (o->schema->cols[c].parent == parent && sift_f2_offer_leaf(o, c) == leaf)
		{
			const char *path = o->schema->cols[c].path;
			const size_t len = strlen(path);

			return len > 4 && strcmp(path + len - 4, "#key") == 0;
		}
	return false;
}

bool
sift_agg_preagg_bind_map(const SiftAggSpec *spec, const int *agg_leaf, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb)
{
	const int	dim = cd->ndims - 1;
	int			parent = -1;

	if ((cd->flags & SIFT_PCUBE_LIST) || cd->ndims < 1 || cd->ndims > 2 || cd->dim_kind[dim] != SIFT_PDIM_DICT32)
		return false;
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];
		const int	p = agg_leaf[j] < 0 ? -1 : o->schema->cols[agg_leaf[j]].parent;
		List	   *path;

		if (a->kind == SAGG_COUNT_STAR)
			continue;
		if (a->arg.jmember == 0 || p < 0 || (parent >= 0 && p != parent) || pb->agg[j].src != ASRC_MEAS)
			return false;
		parent = p;
		path = sift_agg_member_path(spec, a->arg.jmember);
		pb->agg[j].member = strVal(llast(path));
		list_free(path);
	}
	if (parent < 0 || !map_key(o, cd->dim_leaf[dim], parent))
		return false;
	pb->map_dim = dim;
	return true;
}

static void
map_counts(const SiftAggSpec *spec, uint64 rows, AggAcc *acc)
{
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].kind == SAGG_COUNT_STAR)
			acc[j].n = rows;
}

bool
sift_agg_preagg_fold_map(SiftAggPreagg *pa, const SiftAggSpec *spec, const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggGran *gran)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	const int	dim = pb->map_dim;
	const SiftGranuleDict *dict = &pb->dict[dim].d;
	int		   *cells = palloc((gran->ncells + 1) * sizeof(int));
	AggAcc	   *acc = palloc0((gran->ncells + 1) * spec->naggs * sizeof(AggAcc));
	int			ncells = 0;

	for (uint32 i = 0; i < gran->ncells; i++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, i);
		const bool	rows = (grp->dim_null_mask >> dim) & 1;
		AggAcc	   *out = &acc[ncells * spec->naggs];

		if (grp->row_count == 0 || !sift_agg_preagg_cell_passes(pb, cd, o, grp))
			continue;
		if (rows)
		{
			if (dim == 0)
				return false;
			map_counts(spec, grp->row_count, out);
		}
		else
		{
			const uint32 code = sift_granule_dict_code(grp->keys[dim], dict);
			const uint32 off = dict->off[code];
			const uint32 len = dict->off[code + 1] - off;
			bool		matched = false;

			for (int j = 0; j < spec->naggs; j++)
			{
				const AggBind *b = &pb->agg[j];

				if (b->member != NULL && strlen(b->member) == len && memcmp(dict->bytes + off, b->member, len) == 0)
				{
					sift_agg_preagg_meas_acc(&spec->agg[j], sift_pag_measure(cd, grp, b->idx), &out[j]);
					matched = true;
				}
			}
			if (!matched)
				continue;
		}
		cells[ncells++] = (int) i;
	}
	if (dim == 0)
	{
		map_counts(spec, o->gd->nrows, &acc[ncells * spec->naggs]);
		cells[ncells++] = -1;
	}
	sift_agg_preagg_merge_cells(pa, pb, gran, cells, ncells, acc);
	return true;
}
