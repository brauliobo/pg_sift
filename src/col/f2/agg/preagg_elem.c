/*
 * col/f2/agg/preagg_elem.c - what the row cubes (preagg.c), the cubes of element maps (map_preagg.c) and of two-level aggregates (two_preagg.c) share: where a leaf is in a cube, and the
 * dictionaries of the part that name the strings of its codes.
 */
#include "postgres.h"

#include "agg/group/fast.h"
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
