/*
 * col/f2/preagg/elem.c - which cubes of the elements of its maps and arrays a part gets (col/f2/preagg/elem.h).
 */
/* check-memory: allow-allocs the keys of the elements of the first granule of a part, once per plan */
#include "core/host.h"

#include "col/f2/preagg/elem.h"
#include "core/hash.h"
#include "port/pg_bitutils.h"

#define PAG_MAP_GROUPS			256		/* the most keys a granule has in the cube of the elements of a map or an array */

/* The measure a value leaf of a map or an element is: an integer or a float8 */
static bool
map_measure(const SiftColIn *c, SiftPreaggMeasKind *kind)
{
	if (c->key_leaf || c->astext || c->hint != SIFT_CHINT_AUTO || c->promo != NULL)
		return false;
	*kind = c->kind == SIFT_CELL_F8 ? SIFT_PMEAS_F8 : SIFT_PMEAS_INT64;
	return c->kind == SIFT_CELL_F8 || c->kind == SIFT_CELL_INT;
}

/* The group of the arrays a leaf is an element of (its lengths, a column of the rows) is a map: one of its leaves is the `#key` leaf */
static bool
map_group(const SiftRows *rows, int group1)
{
	for (int c = 0; rows->map_key != NULL && c < rows->ncols; c++)
		if (rows->map_key[c] && rows->cols[c].group1 == group1)
			return true;
	return false;
}

/* The group of the elements is an array of objects or strings that is a column of the rows */
static bool
list_group(const SiftRows *rows, int group1)
{
	return group1 != 0 && rows->cols[group1 - 1].group1 == 0 && !map_group(rows, group1);
}

/* The flags of the cube of the elements a string leaf groups (the `#key` leaf of a map, or a leaf of an array of objects or of strings that is a column of the rows), 0: it groups none */
static uint8
elem_cube_flags(const SiftRows *rows, const SiftDictEnc *const *dicts, int c)
{
	const SiftColIn *key = &rows->cols[c];

	if (key->kind != SIFT_CELL_STR || key->group1 == 0 || !sift_pag_dict_codes_kept(key, dicts != NULL ? dicts[c] : NULL))
		return 0;
	if (rows->map_key != NULL && rows->map_key[c])
		return SIFT_PCUBE_ELEMENTS;
	return list_group(rows, key->group1) ? SIFT_PCUBE_KIND : 0;
}

/* The elements of the arrays of the first n rows */
static int
elem_values(const SiftRows *rows, int group1, int n)
{
	const SiftColIn *len = &rows->cols[group1 - 1];

	return (int) (len->eoff[n] - len->eoff[0]);
}

/* An integer leaf of an array that is a dimension of its elements: a plain integer of few values */
static bool
int_dim(const SiftRows *rows, int c)
{
	const SiftColIn *col = &rows->cols[c];
	SiftPreaggMeasKind kind;
	uint32		nd;

	if (col->kind != SIFT_CELL_INT || !list_group(rows, col->group1) || !map_measure(col, &kind))
		return false;
	nd = sift_pag_sample_distinct(col, elem_values(rows, col->group1, rows->nrows), PAG_MAP_GROUPS);
	return nd > 0 && nd < PAG_MAP_GROUPS;
}

static bool
listed(const int *v, int n, int leaf)
{
	for (int i = 0; i < n; i++)
		if (v[i] == leaf)
			return true;
	return false;
}

/* The leaf may be a measure of the elements of group1: the rollup of the option preagg names it, or names no measure of those elements */
static bool
declared_meas(const SiftRows *rows, int group1, int leaf)
{
	const SiftPreaggDecl *dc = rows->preagg_decl;
	bool		any = false;

	for (int i = 0; dc != NULL && i < dc->nrmeas; i++)
	{
		if (dc->rmeas[i] == leaf)
			return true;
		any |= dc->rmeas[i] < rows->ncols && rows->cols[dc->rmeas[i]].group1 == group1;
	}
	return !any;
}

/* The first measure of the cube whose leaf the option buckets names counts its values in bins */
static void
add_bins(const SiftPreaggDecl *dc, SiftPreaggCubeDesc *cd)
{
	for (int m = 0; dc != NULL && m < cd->nmeasures; m++)
		for (int b = 0; b < dc->nbuckets; b++)
			if (dc->bleaf[b] == cd->meas_leaf[m])
			{
				cd->bin_meas = (uint8) (m + 1);
				memcpy(cd->bin_cut, dc->bcut[b], sizeof(cd->bin_cut));
				return;
			}
}

/* A cube of the elements of dims of at most groups cells a granule, whose measures are the other numeric leaves of the same elements (the declared ones) */
static void
add_cube(const SiftRows *rows, SiftPreaggPlan *plan, uint8 flags, const int *dims, const uint8 *dkind, int ndims, uint32 groups, const int *dist, int ndist)
{
	SiftPreaggCubeDesc *cd;
	const int	group1 = rows->cols[dims[ndims - 1]].group1;

	Assert(plan->ncubes < lengthof(plan->cube));
	cd = &plan->cube[plan->ncubes++];

	*cd = (SiftPreaggCubeDesc) {.ndims = (uint8) ndims,.flags = flags,.max_groups_per_gran = groups};
	for (int d = 0; d < ndims; d++)
	{
		cd->dim_leaf[d] = (uint16) dims[d];
		cd->dim_kind[d] = dkind[d];
	}
	for (int v = 0; v < rows->ncols && cd->nmeasures < SIFT_PREAGG_MAX_MEAS; v++)
	{
		SiftPreaggMeasKind kind;

		if (!listed(dims, ndims, v) && rows->cols[v].group1 == group1 && map_measure(&rows->cols[v], &kind) && declared_meas(rows, group1, v))
		{
			cd->meas_leaf[cd->nmeasures] = (uint16) v;
			cd->meas_kind[cd->nmeasures++] = (uint8) kind;
		}
	}
	add_bins(rows->preagg_decl, cd);
	if (cd->bin_meas != 0)
	{
		if (flags & SIFT_PCUBE_LIST)
			cd->flags |= SIFT_PCUBE_PER_FACT;
		for (int i = 0; i < ndist && cd->ndistinct < 2; i++)
			if (!listed(dims, ndims, dist[i]))
				cd->dist_leaf[cd->ndistinct++] = (uint16) dist[i];
	}
}

static bool
joint_fits(const SiftRows *rows, const SiftDictEnc *const *dicts, const int *dims, const uint8 *dkind, int ndims, uint32 cap)
{
	const SiftColIn *len = &rows->cols[rows->cols[dims[ndims - 1]].group1 - 1];
	const bool	row_dim = rows->cols[dims[0]].group1 == 0;
	const int	n = Min(rows->nrows, SIFT_GRANULE_ROWS);
	const uint32 size = pg_nextpower2_32(cap * 2);
	uint64	   *seen = palloc0(size * sizeof(uint64));
	uint32		groups = 0;

	for (int r = 0; r < n && groups < cap; r++)
	{
		const int	first = (int) (len->eoff[r] - len->eoff[0]);
		const int	end = (int) (len->eoff[r + 1] - len->eoff[0]);

		for (int e = first - row_dim; e < end && groups < cap; e++)
		{
			uint64		h = e < first;
			uint32		at;

			for (int d = 0; d < ndims; d++)
			{
				const int	leaf = dims[d];
				const SiftColIn *c = &rows->cols[leaf];
				const int64	key = c->group1 != 0 && e < first ? 0 :
					sift_pag_plan_key(c, dicts != NULL ? dicts[leaf] : NULL, dkind[d], c->group1 == 0 ? r : e);

				h = sift_fmix64(h ^ (uint64) key) + d;
			}
			h |= 1;
			for (at = (uint32) h & (size - 1); seen[at] != 0 && seen[at] != h; at = (at + 1) & (size - 1))
				;
			groups += seen[at] == 0;
			seen[at] = h;
		}
	}
	pfree(seen);
	return groups < cap;
}

/* Of dims, in their order, those whose groups fit one cube of at most cap groups together with the ones taken before them, moved to the front: how many */
static int
joint_prefix(const SiftRows *rows, const SiftDictEnc *const *dicts, int *dims, uint8 *dkind, int nd, uint32 cap)
{
	int			n = 0;

	for (int d = 0; d < nd; d++)
	{
		const int	dim = dims[d];
		const uint8 kind = dkind[d];

		dims[d] = dims[n];
		dkind[d] = dkind[n];
		dims[n] = dim;
		dkind[n] = kind;
		n += n == 0 || joint_fits(rows, dicts, dims, dkind, n + 1, cap);
	}
	return n;
}

/* The leaf is a dimension the rollup of the option preagg declares */
static bool
declared_dim(const SiftRows *rows, int c)
{
	const SiftPreaggDecl *dc = rows->preagg_decl;

	return dc != NULL && listed(dc->rdim, dc->nrdims, c);
}

/* The option preagg declares dimensions of the elements of the list of lengths column l */
static bool
list_declared(const SiftRows *rows, int l)
{
	for (int c = 0; c < rows->ncols; c++)
		if (rows->cols[c].group1 == l + 1 && declared_dim(rows, c))
			return true;
	return false;
}

/* Of the array of objects of lengths column l: the dimensions its cubes group by, the declared ones when the rollup names some, of what kind each is */
static int
list_dims(const SiftRows *rows, const SiftDictEnc *const *dicts, int l, bool declared, int *dims, uint8 *dkind)
{
	int			nd = 0;

	for (int c = 0; c < rows->ncols && nd < SIFT_PREAGG_MAX_DIMS; c++)
	{
		const bool	str = rows->cols[c].group1 == l + 1 && elem_cube_flags(rows, dicts, c) != 0;
		SiftPreaggMeasKind kind;

		if (declared && !declared_dim(rows, c))
			continue;
		if (str || (rows->cols[c].group1 == l + 1 && (declared ? rows->cols[c].kind == SIFT_CELL_INT && map_measure(&rows->cols[c], &kind) : int_dim(rows, c))))
		{
			dims[nd] = c;
			dkind[nd++] = str ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;
		}
	}
	return nd;
}

static bool
group_has_buckets(const SiftRows *rows, int group1)
{
	const SiftPreaggDecl *dc = rows->preagg_decl;

	for (int b = 0; dc != NULL && b < dc->nbuckets; b++)
		if (dc->bleaf[b] < rows->ncols && rows->cols[dc->bleaf[b]].group1 == group1)
			return true;
	return false;
}

/*
 * Of the array of objects of lengths column l: the cube of the dimensions whose groups fit together (all of them when they do, else those that fit with the ones before them), which answers
 * each of them too, and one of each integer dimension it leaves out; a declared list the cube of its dimensions together when their groups fit, then one of each integer dimension (those of
 * strings are sift_pag_add_elem_cubes's), with no byte budget
 */
static void
add_list_cubes(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, int l, const int *dist, int ndist)
{
	const bool	declared = list_declared(rows, l);
	const uint32 groups = declared ? SIFT_PAG_DECLARED_GROUPS : PAG_MAP_GROUPS;
	int			dims[SIFT_PREAGG_MAX_DIMS];
	uint8		dkind[SIFT_PREAGG_MAX_DIMS];
	const int	nd = list_dims(rows, dicts, l, declared, dims, dkind);
	const bool	room = nd > 1 && plan->ncubes < SIFT_PREAGG_MAX_CUBES;
	const int	nj = !room ? 0 : declared ? (joint_fits(rows, dicts, dims, dkind, nd, groups) ? nd : 0) : joint_prefix(rows, dicts, dims, dkind, nd, groups);

	if (nj > 1)
		add_cube(rows, plan, SIFT_PCUBE_KIND, dims, dkind, nj, groups, dist, ndist);
	if (group_has_buckets(rows, l + 1) && nd >= 3 && nj != 2 && plan->ncubes < SIFT_PREAGG_MAX_CUBES &&
		(nj > 2 || joint_fits(rows, dicts, dims, dkind, 2, groups)))
		add_cube(rows, plan, SIFT_PCUBE_KIND, dims, dkind, 2, groups, dist, ndist);
	for (int d = declared || nj < 2 ? 0 : nj; d < nd && plan->ncubes < SIFT_PREAGG_MAX_CUBES; d++)
		if (dkind[d] == SIFT_PDIM_INT64)
			add_cube(rows, plan, SIFT_PCUBE_KIND, &dims[d], &dkind[d], 1, groups, dist, ndist);
}

static bool
group_has_rollup(const SiftRows *rows, int group1)
{
	const SiftPreaggDecl *dc = rows->preagg_decl;

	for (int i = 0; dc != NULL && i < dc->nrdims; i++)
		if (dc->rdim[i] < rows->ncols && rows->cols[dc->rdim[i]].group1 == group1)
			return true;
	return false;
}

/* Priority tier of element group1: 0 = buckets, 1 = rollup(...), 2 = other paths */
static int
elem_group_tier(const SiftRows *rows, int group1)
{
	if (group_has_buckets(rows, group1))
		return 0;
	if (group_has_rollup(rows, group1))
		return 1;
	return 2;
}

static void
add_tier_cubes(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, const int *dist, int ndist, int tier)
{
	const uint8 dict32 = SIFT_PDIM_DICT32;

	for (int c = 0; c < rows->ncols && plan->ncubes < SIFT_PREAGG_MAX_CUBES; c++)
	{
		const uint8 flags = elem_cube_flags(rows, dicts, c);

		if (flags != 0 && elem_group_tier(rows, rows->cols[c].group1) == tier &&
			(flags != SIFT_PCUBE_KIND || !list_declared(rows, rows->cols[c].group1 - 1) || declared_dim(rows, c)))
			add_cube(rows, plan, flags, &c, &dict32, 1, declared_dim(rows, c) ? SIFT_PAG_DECLARED_GROUPS : PAG_MAP_GROUPS, dist, ndist);
	}
	for (int l = 0; l < rows->ncols && plan->ncubes < SIFT_PREAGG_MAX_CUBES; l++)
		if (rows->cols[l].hint == SIFT_CHINT_LIST && list_group(rows, l + 1) && elem_group_tier(rows, l + 1) == tier)
			add_list_cubes(rows, dicts, plan, l, dist, ndist);
}

static void
add_map_row_cube(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, int row_first, int row_last, const uint32 *rank, int key, const int *dist, int ndist)
{
	const SiftPreaggCubeDesc *best = NULL;
	uint32		best_rank = UINT32_MAX;

	for (int k = row_first; k < row_last; k++)
	{
		const SiftPreaggCubeDesc *row = &plan->cube[k];
		int			dims[2];
		uint8		dkind[2];

		if (row->ndims != 1 || rank[k] >= best_rank)
			continue;
		dims[0] = row->dim_leaf[0];
		dims[1] = key;
		dkind[0] = row->dim_kind[0];
		dkind[1] = SIFT_PDIM_DICT32;
		if (joint_fits(rows, dicts, dims, dkind, 2, PAG_MAP_GROUPS))
		{
			best = row;
			best_rank = rank[k];
		}
	}
	if (best != NULL)
	{
		const int	dims[] = {best->dim_leaf[0], key};
		const uint8 dkind[] = {best->dim_kind[0], SIFT_PDIM_DICT32};

		add_cube(rows, plan, SIFT_PCUBE_ELEMENTS, dims, dkind, 2, PAG_MAP_GROUPS, dist, ndist);
	}
}

void
sift_pag_add_elem_cubes(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, const int *dist, int ndist, bool explicit_only)
{
	if (explicit_only)
	{
		add_tier_cubes(rows, dicts, plan, dist, ndist, 0);
		add_tier_cubes(rows, dicts, plan, dist, ndist, 1);
	}
	else
		add_tier_cubes(rows, dicts, plan, dist, ndist, 2);
}

void
sift_pag_add_map_row_cubes(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, int row_first, int row_last, const uint32 *rank, const int *dist, int ndist)
{
	const int	nelem = plan->ncubes;

	if (row_first >= row_last)
		return;
	for (int pass = 0; pass < 2; pass++)
		for (int k = 0; k < nelem && plan->ncubes < SIFT_PREAGG_MAX_CUBES; k++)
			if ((plan->cube[k].flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && plan->cube[k].ndims == 1 &&
				(plan->cube[k].bin_meas != 0) == (pass == 0))
				add_map_row_cube(rows, dicts, plan, row_first, row_last, rank, plan->cube[k].dim_leaf[0], dist, ndist);
}
