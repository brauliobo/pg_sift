/*
 * col/f2/agg/preagg_elem.c - what the row cubes (preagg.c), the cubes of element maps (map_preagg.c) and of two-level aggregates (two_preagg.c) share: where a leaf is in a cube, and the
 * dictionaries of the part that name the strings of its codes.
 */
#include "postgres.h"

#include "agg/group/fast.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/preagg.h"
#include "col/granule/granule.h"

bool
sift_agg_preagg_fn_map(SiftAggElemFn fn)
{
	return fn >= SAGG_E_EACH;
}

bool
sift_agg_preagg_fn_ok(SiftAggElemFn fn)
{
	return sift_agg_preagg_fn_map(fn) || fn == SAGG_E_RECORDSET || fn == SAGG_E_ELEMS_TEXT || fn == SAGG_E_MEMBERS;
}

int
sift_agg_preagg_find_dim(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] == leaf)
			return d;
	return -1;
}

int
sift_agg_preagg_find_meas(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->nmeasures; i++)
		if (cd->meas_leaf[i] == leaf)
			return i;
	return -1;
}

int
sift_agg_preagg_find_dist(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->ndistinct; i++)
		if (cd->dist_leaf[i] == leaf)
			return i;
	return -1;
}

static SiftKeyDict
key_dict(const SiftF2GranOffer *o, const SiftPartDict *pd)
{
	return (SiftKeyDict) {.d = {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true},.gen = sift_agg_dict_gen(o->rel, o->desc->part_gen)};
}

bool
sift_agg_preagg_dim_dicts(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, SiftKeyDict *dict)
{
	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPartDict *pd = cd->dim_kind[d] == SIFT_PDIM_DICT32 ? sift_part_dict_load(o->rel, o->part, cd->dim_leaf[d], SIFT_DICT_KIND_STR) : NULL;

		if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && pd == NULL)
			return false;
		if (pd != NULL)
			dict[d] = key_dict(o, pd);
	}
	return true;
}

bool
sift_agg_preagg_dist_dict(const SiftF2GranOffer *o, int leaf, bool is_str, SiftKeyDict *out)
{
	const SiftPartDict *pd = sift_part_dict_load(o->rel, o->part, leaf, SIFT_DICT_KIND_STR);

	if (is_str != (pd != NULL))
		return false;
	if (pd != NULL)
		*out = key_dict(o, pd);
	return true;
}

static bool
sift_agg_preagg_dist_ref_ok(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int d, int b, bool is_str)
{
	const SiftPreaggDistRef *ref = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
	const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

	if (mode == SIFT_PDIST_EMPTY)
		return true;
	if (mode == SIFT_PDIST_OVERFLOW)
		return false;
	return is_str ? (mode == SIFT_PDIST_U32_LIST || mode == SIFT_PDIST_DICT_BM) : (mode == SIFT_PDIST_I64_LIST);
}

void
sift_agg_preagg_dict_str_vec(SiftVec *v, const SiftKeyDict *dict, int64 code_key, uint32 n)
{
	if (v->type == SVEC_STRVIEW)
	{
		const uint32 code = sift_granule_dict_code(code_key, &dict->d);

		((SiftStrView *) v->data)[n] = sift_vstr_make(dict->d.bytes + dict->d.off[code], dict->d.off[code + 1] - dict->d.off[code]);
	}
	else if (v->type == SVEC_I32)
		((int32 *) v->data)[n] = (int32) code_key;
	else
		((int64 *) v->data)[n] = code_key;
}

bool
sift_agg_preagg_dist_gran_ok(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, int naggs, const int *dist, const bool *dist_str, const uint8 *bin_mask)
{
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	for (int j = 0; j < naggs; j++)
	{
		const int	d = dist[j];
		const bool	is_str = dist_str[j];

		if (d < 0)
			continue;
		for (uint32 c = 0; c < gran->ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

			if (grp->row_count == 0)
				continue;
			for (int b = 0; b < nb; b++)
			{
				if (bin_mask != NULL && cd->bin_meas != 0 && !((bin_mask[j] >> b) & 1))
					continue;
				if (!sift_agg_preagg_dist_ref_ok(cd, grp, d, b, is_str))
					return false;
			}
		}
	}
	return true;
}
