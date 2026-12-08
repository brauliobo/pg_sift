/*
 * col/f2/preagg/elem.c - which cubes of the elements of its maps and arrays a part gets (col/f2/preagg/elem.h).
 */
/* check-memory: allow-allocs the keys of the elements of the first granule of a part, once per plan */
#include "core/host.h"

#include "col/f2/preagg/elem.h"
#include "core/hash.h"
#include "port/pg_bitutils.h"

#define PAG_MAP_GROUPS			256		/* the most keys a granule has in the cube of the elements of a map or an array */
#define PAG_BUCKET_LIST_GROUPS	2048
#define PAG_MAP_ROW_GROUPS		1024	/* the most cells a granule holds in an entity/month-keyed bucketed element or list cube */
#define PAG_MAP_ROW_ELEM_GROUPS	2048	/* the most cells a granule holds in a 4-dim (entity, month, row_dim, map_key) cube */
#define PAG_MAP_ROW_DIMS		5		/* top candidate low-cardinality row dims emitted for primary bucketed map/list cubes */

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

/* A cube of the elements of group1 (and dims) of at most groups cells a granule, whose measures are the other numeric leaves of the same elements (the declared ones) */
static void
add_cube_group(const SiftRows *rows, SiftPreaggPlan *plan, uint8 flags, int group1, const int *dims, const uint8 *dkind, int ndims, uint32 groups, const int *dist, int ndist)
{
	SiftPreaggCubeDesc *cd;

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

static void
add_cube(const SiftRows *rows, SiftPreaggPlan *plan, uint8 flags, const int *dims, const uint8 *dkind, int ndims, uint32 groups, const int *dist, int ndist)
{
	add_cube_group(rows, plan, flags, rows->cols[dims[ndims - 1]].group1, dims, dkind, ndims, groups, dist, ndist);
}

static bool
joint_fits_group(const SiftRows *rows, const SiftDictEnc *const *dicts, uint8 flags, int group1, const int *dims, const uint8 *dkind, int ndims, uint32 cap)
{
	const SiftColIn *len = &rows->cols[group1 - 1];
	const bool	row_dim = (flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && rows->cols[dims[0]].group1 == 0;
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

static bool
joint_fits(const SiftRows *rows, const SiftDictEnc *const *dicts, uint8 flags, const int *dims, const uint8 *dkind, int ndims, uint32 cap)
{
	return joint_fits_group(rows, dicts, flags, rows->cols[dims[ndims - 1]].group1, dims, dkind, ndims, cap);
}

/* Of dims, in their order, those whose groups fit one cube of at most cap groups together with the ones taken before them, moved to the front: how many */
static int
joint_prefix(const SiftRows *rows, const SiftDictEnc *const *dicts, uint8 flags, int *dims, uint8 *dkind, int nd, uint32 cap)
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
		n += n == 0 || joint_fits(rows, dicts, flags, dims, dkind, n + 1, cap);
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

static int
pick_enum_leaf(const SiftRows *rows, const SiftDictEnc *const *dicts, int group1, const int *dims, int ndims)
{
	int			best = -1;
	uint32		best_card = UINT32_MAX;

	if (dicts == NULL)
		return -1;
	for (int c = 0; c < rows->ncols; c++)
	{
		if (rows->cols[c].group1 != group1 || listed(dims, ndims, c) ||
			elem_cube_flags(rows, dicts, c) != SIFT_PCUBE_KIND ||
			dicts[c]->n == 0 || dicts[c]->n > SIFT_PAG_ENUM_SLOTS)
			continue;
		if (dicts[c]->n <= best_card)
		{
			best_card = dicts[c]->n;
			best = c;
		}
	}
	return best;
}

static void
attach_elem_enum(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggCubeDesc *cd, int group1)
{
	int			el;

	if (!(cd->flags & SIFT_PCUBE_PER_FACT) || (cd->flags & SIFT_PCUBE_ELEM_ENUM))
		return;
	el = pick_enum_leaf(rows, dicts, group1, (int[]) {
						cd->ndims > 0 ? cd->dim_leaf[0] : -1,
						cd->ndims > 1 ? cd->dim_leaf[1] : -1,
						cd->ndims > 2 ? cd->dim_leaf[2] : -1,
						cd->ndims > 3 ? cd->dim_leaf[3] : -1}, cd->ndims);
	if (el < 0)
		return;
	cd->flags |= SIFT_PCUBE_ELEM_ENUM | (cd->bin_meas ? SIFT_PCUBE_ELEM_ENUM_NN : 0);
	cd->enum_leaf = (uint16) el;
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
	const bool	bucketed = group_has_buckets(rows, l + 1);
	const uint32 groups = declared ? SIFT_PAG_DECLARED_GROUPS : PAG_MAP_GROUPS;
	int			dims[SIFT_PREAGG_MAX_DIMS] = {0};
	uint8		dkind[SIFT_PREAGG_MAX_DIMS] = {0};
	const int	nd = list_dims(rows, dicts, l, declared, dims, dkind);
	const int	pair[] = {dims[0], dims[1]};
	const uint8 pair_kind[] = {dkind[0], dkind[1]};
	const bool	room = nd > 1 && plan->ncubes < SIFT_PREAGG_MAX_CUBES;
	const int	nj = !room ? 0 : declared ? (joint_fits(rows, dicts, SIFT_PCUBE_KIND, dims, dkind, nd, groups) ? nd : 0) : joint_prefix(rows, dicts, SIFT_PCUBE_KIND, dims, dkind, nd, groups);

	if (nj > 1)
		add_cube(rows, plan, SIFT_PCUBE_KIND, dims, dkind, nj, groups, dist, ndist);
	if (bucketed && room && (nj != 2 || dims[1] != pair[1]) && plan->ncubes < SIFT_PREAGG_MAX_CUBES)
	{
		if ((nj > 2 && dims[1] == pair[1]) || joint_fits(rows, dicts, SIFT_PCUBE_KIND, pair, pair_kind, 2, groups))
			add_cube(rows, plan, SIFT_PCUBE_KIND, pair, pair_kind, 2, groups, dist, ndist);
		else if (!declared && joint_fits(rows, dicts, SIFT_PCUBE_KIND, pair, pair_kind, 2, PAG_BUCKET_LIST_GROUPS))
		{
			add_cube(rows, plan, SIFT_PCUBE_KIND, pair, pair_kind, 2, PAG_BUCKET_LIST_GROUPS, NULL, 0);
			attach_elem_enum(rows, dicts, &plan->cube[plan->ncubes - 1], l + 1);
		}
	}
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

static int
cube_group1(const SiftRows *rows, const SiftPreaggCubeDesc *cd)
{
	for (int d = cd->ndims - 1; d >= 0; d--)
		if (rows->cols[cd->dim_leaf[d]].group1 != 0)
			return rows->cols[cd->dim_leaf[d]].group1;
	return cd->nmeasures > 0 ? rows->cols[cd->meas_leaf[0]].group1 : 0;
}

static bool
cube_exists_group(const SiftRows *rows, const SiftPreaggPlan *plan, uint8 flags, int group1, const int *dims, const uint8 *dkind, int ndims)
{
	for (int k = 0; k < plan->ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &plan->cube[k];
		bool		same = (cd->flags & SIFT_PCUBE_KIND) == (flags & SIFT_PCUBE_KIND) && cd->ndims == ndims &&
			(group1 == 0 || cube_group1(rows, cd) == group1);

		for (int d = 0; same && d < ndims; d++)
			same = cd->dim_leaf[d] == dims[d] && cd->dim_kind[d] == dkind[d];
		if (same)
			return true;
	}
	return false;
}

static bool
cube_exists(const SiftPreaggPlan *plan, uint8 flags, const int *dims, const uint8 *dkind, int ndims)
{
	return cube_exists_group(NULL, plan, flags, 0, dims, dkind, ndims);
}

static void
add_map_row_cube(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, int row_first, int row_last, const uint32 *rank, int cube_idx, const int *dist, int ndist)
{
	const SiftPreaggCubeDesc *elem = &plan->cube[cube_idx];
	const uint8 flags = elem->flags & SIFT_PCUBE_KIND;
	const int	key = elem->dim_leaf[0];
	const uint8 key_kind = elem->dim_kind[0];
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
		dkind[1] = key_kind;
		if (joint_fits(rows, dicts, flags, dims, dkind, 2, PAG_MAP_GROUPS))
		{
			best = row;
			best_rank = rank[k];
		}
	}
	if (best != NULL)
	{
		const int	dims[] = {best->dim_leaf[0], key};
		const uint8 dkind[] = {best->dim_kind[0], key_kind};

		if (!cube_exists(plan, flags, dims, dkind, 2))
			add_cube(rows, plan, flags, dims, dkind, 2, PAG_MAP_GROUPS, dist, ndist);
	}
}

static int
best_nullflag_leaf(const SiftPreaggPlan *plan, int row_first, int row_last)
{
	for (int k = row_first; k < row_last; k++)
		if (plan->cube[k].ndims == 1 && plan->cube[k].dim_kind[0] == SIFT_PDIM_NULLFLAG)
			return plan->cube[k].dim_leaf[0];
	return -1;
}

static int
sort_entity_leaf(const SiftRows *rows, int nf_leaf)
{
	int			c;
	const SiftColIn *col;

	if (rows->nsort <= 0 || rows->sort_cols == NULL)
		return -1;
	c = rows->sort_cols[0];
	if (c < 0 || c >= rows->ncols || c == nf_leaf || c == rows->time_cols[0] - 1)
		return -1;
	col = &rows->cols[c];
	if (col->kind != SIFT_CELL_INT || col->hint != SIFT_CHINT_AUTO || col->astext || col->group1 != 0)
		return -1;
	return c;
}

static int
date_time_leaf(const SiftRows *rows, int nf_leaf, int ent_leaf)
{
	const int	c = rows->time_cols[0] - 1;
	const SiftColIn *col;
	const int	step = Max(1, rows->nrows / 16384);
	int			nonnull = 0;

	if (c < 0 || c >= rows->ncols || c == nf_leaf || c == ent_leaf)
		return -1;
	col = &rows->cols[c];
	if (col->kind != SIFT_CELL_INT || col->hint != SIFT_CHINT_AUTO || col->astext || col->group1 != 0)
		return -1;
	for (int r = 0; r < rows->nrows; r += step)
	{
		if (col->isnull != NULL && col->isnull[r])
			continue;
		if (col->i[r] < SIFT_PAG_MONTH_DAY_MIN || col->i[r] > SIFT_PAG_MONTH_DAY_MAX)
			return -1;
		nonnull++;
	}
	return nonnull > 0 ? c : -1;
}

bool
sift_pag_plan_derived(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, int fk, int month, int nout, const int *raw, const uint8 *row_card)
{
	const int	first = rows->ncols - nout;
	const int	group1 = rows->cols[first].group1;
	const uint8 flags = SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT;
	const int	enum_exclude[2] = {raw[0], raw[1]};
	const int	enum_leaf = pick_enum_leaf(rows, dicts, group1, enum_exclude, lengthof(enum_exclude));
	int			dist[SIFT_PREAGG_MAX_DIST];
	int			ndist = sift_pag_derived_dist(rows, dicts, first, dist);
	struct
	{
		int			leaf;
		uint8		kind;
		uint32		card;
	} best[PAG_MAP_ROW_DIMS] = {{0}};

	plan->ncols = rows->ncols;
	for (int n = 1; n <= nout; n++)
	{
		const int	dims[4] = {fk, month, first, first + 1};
		const uint8 kinds[4] = {SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PDIM_DICT32, SIFT_PDIM_DICT32};

		if (month >= 0)
			add_cube_group(rows, plan, flags, group1, dims, kinds, n + 2, n == 1 ? 4096 : 8192, NULL, 0);
		add_cube_group(rows, plan, flags, group1, dims + 2, kinds + 2, n, 4096, dist, ndist);
	}
	plan->exempt = (UINT64_C(1) << plan->ncubes) - 1;
	for (int c = 0; month >= 0 && c < first; c++)
	{
		const SiftColIn *col = &rows->cols[c];
		uint32		card;
		uint8		kind;

		if (c == fk || c == month || row_card[c] == 0 || col->hint != SIFT_CHINT_AUTO || col->promo || col->scale)
			continue;
		if (col->kind == SIFT_CELL_INT)
		{
			card = row_card[c];
			kind = SIFT_PDIM_INT64;
		}
		else if (sift_pag_dict_codes_kept(col, dicts[c]))
		{
			card = dicts[c]->n;
			kind = SIFT_PDIM_DICT32;
		}
		else
			continue;
		if (card <= 1 || card > SIFT_PAG_DERIVED_CARD)
			continue;
		for (int i = 0; i < lengthof(best); i++)
			if (best[i].card == 0 || card < best[i].card)
			{
				memmove(&best[i + 1], &best[i], (lengthof(best) - i - 1) * sizeof(best[0]));
				best[i].leaf = c;
				best[i].kind = kind;
				best[i].card = card;
				break;
			}
	}
	for (int i = 0; i < lengthof(best) && best[i].card; i++)
	{
		const int leaf = best[i].leaf;
		const uint8 kind = best[i].kind;

		add_cube_group(rows, plan, flags, group1, (int[]) {fk, month, leaf, first},
					   (uint8[]) {SIFT_PDIM_INT64, SIFT_PDIM_MONTH, kind, SIFT_PDIM_DICT32}, 4, 4096, NULL, 0);
		if (nout == 2)
		{
			add_cube_group(rows, plan, flags, group1, (int[]) {fk, leaf, first, first + 1},
						   (uint8[]) {SIFT_PDIM_INT64, kind, SIFT_PDIM_DICT32, SIFT_PDIM_DICT32}, 4, 4096, NULL, 0);
			add_cube_group(rows, plan, flags, group1, (int[]) {month, leaf, first, first + 1},
						   (uint8[]) {SIFT_PDIM_MONTH, kind, SIFT_PDIM_DICT32, SIFT_PDIM_DICT32}, 4, 4096, &fk, 1);
		}
	}
	for (int i = 0; i < plan->ncubes; i++)
	{
		SiftPreaggCubeDesc *cd = &plan->cube[i];

		if (enum_leaf >= 0)
		{
			cd->flags |= SIFT_PCUBE_ELEM_ENUM | (cd->bin_meas ? SIFT_PCUBE_ELEM_ENUM_NN : 0);
			cd->enum_leaf = enum_leaf;
		}
	}
	return plan->ncubes != 0;
}

static void
add_elem_combo_group(const SiftRows *rows, SiftPreaggPlan *plan, uint8 flags, int group1, int nf_leaf, int d0, uint8 k0, int d1, uint8 k1, int elem_leaf, uint8 elem_kind, uint32 groups, const int *dist, int ndist)
{
	int			dims[SIFT_PREAGG_MAX_DIMS];
	uint8		dkind[SIFT_PREAGG_MAX_DIMS];
	int			nd = 0;

	if (plan->ncubes >= SIFT_PREAGG_MAX_CUBES)
		return;
	if (nf_leaf >= 0 && nd < SIFT_PREAGG_MAX_DIMS)
	{
		dims[nd] = nf_leaf;
		dkind[nd++] = SIFT_PDIM_NULLFLAG;
	}
	if (d0 >= 0 && nd < SIFT_PREAGG_MAX_DIMS)
	{
		dims[nd] = d0;
		dkind[nd++] = k0;
	}
	if (d1 >= 0 && nd < SIFT_PREAGG_MAX_DIMS)
	{
		dims[nd] = d1;
		dkind[nd++] = k1;
	}
	if (elem_leaf >= 0)
	{
		if (nd >= SIFT_PREAGG_MAX_DIMS)
			return;
		dims[nd] = elem_leaf;
		dkind[nd++] = elem_kind;
	}
	if (!cube_exists_group(rows, plan, flags, group1, dims, dkind, nd))
		add_cube_group(rows, plan, flags, group1, dims, dkind, nd, groups, dist, ndist);
}

static void
add_elem_combo(const SiftRows *rows, SiftPreaggPlan *plan, uint8 flags, int nf_leaf, int d0, uint8 k0, int d1, uint8 k1, int elem_leaf, uint8 elem_kind, uint32 groups, const int *dist, int ndist)
{
	add_elem_combo_group(rows, plan, flags, rows->cols[elem_leaf].group1, nf_leaf, d0, k0, d1, k1, elem_leaf, elem_kind, groups, dist, ndist);
}

static bool
is_primary_bucket_cube(const SiftRows *rows, const SiftPreaggPlan *plan, int k)
{
	const SiftPreaggCubeDesc *cd = &plan->cube[k];

	if (cd->ndims != 1 || cd->bin_meas == 0)
		return false;
	if ((cd->flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS)
		return true;
	if ((cd->flags & SIFT_PCUBE_KIND) != SIFT_PCUBE_KIND)
		return false;
	for (int j = 0; j < k; j++)
		if (plan->cube[j].ndims == 1 && (plan->cube[j].flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_KIND &&
			rows->cols[plan->cube[j].dim_leaf[0]].group1 == rows->cols[cd->dim_leaf[0]].group1)
			return false;
	return true;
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

static int
dist_without_leaf(const int *dist, int ndist, int drop_leaf, int *out)
{
	int			n = 0;

	for (int i = 0; i < ndist && n < SIFT_PREAGG_MAX_DIST; i++)
		if (dist[i] != drop_leaf)
			out[n++] = dist[i];
	return n;
}

static void
add_map_row_dim_cubes(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, uint8 flags, int g1,
					  int nf_leaf, int ent_leaf, int mon_leaf, int elem_leaf, uint8 elem_kind,
					  const int *cand_dims, const uint8 *cand_kinds, int ncand, const int *dist, int ndist)
{
	const uint32 groups = flags == SIFT_PCUBE_ELEMENTS ? PAG_MAP_ROW_ELEM_GROUPS : PAG_MAP_ROW_GROUPS;
	int			emitted = 0;

	for (int i = 0; i < ncand && emitted < PAG_MAP_ROW_DIMS && plan->ncubes < SIFT_PREAGG_MAX_CUBES; i++)
	{
		const int	rdim = cand_dims[i];
		const uint8 rkind = cand_kinds[i];
		int			dims[SIFT_PREAGG_MAX_DIMS];
		uint8		dkind[SIFT_PREAGG_MAX_DIMS];
		int			nd = 0;

		if (rdim == ent_leaf || rdim == mon_leaf || rdim == nf_leaf || rdim < 0 || rdim >= rows->ncols)
			continue;
		if (flags == SIFT_PCUBE_KIND && nf_leaf >= 0 && nd < SIFT_PREAGG_MAX_DIMS)
		{
			dims[nd] = nf_leaf;
			dkind[nd++] = SIFT_PDIM_NULLFLAG;
		}
		if (ent_leaf >= 0 && nd < SIFT_PREAGG_MAX_DIMS)
		{
			dims[nd] = ent_leaf;
			dkind[nd++] = SIFT_PDIM_INT64;
		}
		if (mon_leaf >= 0 && nd < SIFT_PREAGG_MAX_DIMS)
		{
			dims[nd] = mon_leaf;
			dkind[nd++] = SIFT_PDIM_MONTH;
		}
		if (nd >= SIFT_PREAGG_MAX_DIMS)
			continue;
		dims[nd] = rdim;
		dkind[nd++] = rkind;
		if (elem_leaf >= 0)
		{
			if (nd >= SIFT_PREAGG_MAX_DIMS)
				continue;
			dims[nd] = elem_leaf;
			dkind[nd++] = elem_kind;
		}
		if (cube_exists_group(rows, plan, flags, g1, dims, dkind, nd) ||
			!joint_fits_group(rows, dicts, flags, g1, dims, dkind, nd, groups))
			continue;
		add_cube_group(rows, plan, flags, g1, dims, dkind, nd, groups, dist, ndist);
		if (flags == SIFT_PCUBE_KIND)
			attach_elem_enum(rows, dicts, &plan->cube[plan->ncubes - 1], g1);
		emitted++;
	}
}

void
sift_pag_add_map_row_cubes(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, int row_first, int row_last, const uint32 *rank, const int *cand_dims, const uint8 *cand_kinds, int ncand, const int *dist, int ndist)
{
	const int	nelem = plan->ncubes;
	const int	nf_leaf = row_first < row_last ? best_nullflag_leaf(plan, row_first, row_last) : -1;
	const int	ent_leaf = sort_entity_leaf(rows, nf_leaf);
	const int	mon_leaf = date_time_leaf(rows, nf_leaf, ent_leaf);
	int			ent_dist[SIFT_PREAGG_MAX_DIST];
	const int	n_ent_dist = ent_leaf >= 0 ? dist_without_leaf(dist, ndist, ent_leaf, ent_dist) : ndist;

	for (int k = 0; k < nelem && plan->ncubes < SIFT_PREAGG_MAX_CUBES; k++)
		if (is_primary_bucket_cube(rows, plan, k))
		{
			const uint8 flags = plan->cube[k].flags & SIFT_PCUBE_KIND;
			const int	el = plan->cube[k].dim_leaf[0];
			const uint8 ek = plan->cube[k].dim_kind[0];
			const int	g1 = rows->cols[el].group1;

			if (flags == SIFT_PCUBE_ELEMENTS && row_first < row_last)
				add_map_row_cube(rows, dicts, plan, row_first, row_last, rank, k, dist, ndist);
			if (flags == SIFT_PCUBE_KIND)
			{
				const int	before = plan->ncubes;

				if (nf_leaf >= 0)
					add_elem_combo(rows, plan, flags, nf_leaf, -1, 0, -1, 0, el, ek, PAG_MAP_GROUPS, dist, ndist);
				if (ent_leaf >= 0)
					add_elem_combo(rows, plan, flags, nf_leaf, ent_leaf, SIFT_PDIM_INT64, -1, 0, el, ek, PAG_MAP_ROW_GROUPS, dist, ndist);
				if (mon_leaf >= 0)
					add_elem_combo(rows, plan, flags, nf_leaf, mon_leaf, SIFT_PDIM_MONTH, -1, 0, el, ek, PAG_MAP_ROW_GROUPS, dist, ndist);
				if (ent_leaf >= 0 && mon_leaf >= 0)
					add_elem_combo(rows, plan, flags, nf_leaf, ent_leaf, SIFT_PDIM_INT64, mon_leaf, SIFT_PDIM_MONTH, el, ek, PAG_MAP_ROW_GROUPS, dist, ndist);
				for (int j = before; j < plan->ncubes; j++)
					attach_elem_enum(rows, dicts, &plan->cube[j], g1);
			}
			else
			{
				if (ent_leaf >= 0)
					add_elem_combo(rows, plan, flags, nf_leaf, ent_leaf, SIFT_PDIM_INT64, -1, 0, el, ek, PAG_MAP_ROW_GROUPS, dist, ndist);
				if (mon_leaf >= 0)
					add_elem_combo(rows, plan, flags, nf_leaf, mon_leaf, SIFT_PDIM_MONTH, -1, 0, el, ek, PAG_MAP_ROW_GROUPS, dist, ndist);
				if (ent_leaf >= 0 && mon_leaf >= 0)
					add_elem_combo(rows, plan, flags, nf_leaf, ent_leaf, SIFT_PDIM_INT64, mon_leaf, SIFT_PDIM_MONTH, el, ek, PAG_MAP_ROW_GROUPS, dist, ndist);
			}
			if (flags == SIFT_PCUBE_KIND)
			{
				const int	before = plan->ncubes;

				if (ent_leaf >= 0 && mon_leaf >= 0)
					add_elem_combo_group(rows, plan, flags, g1, nf_leaf, ent_leaf, SIFT_PDIM_INT64, mon_leaf, SIFT_PDIM_MONTH, -1, 0, PAG_MAP_ROW_GROUPS, n_ent_dist > 0 ? ent_dist : NULL, n_ent_dist);
				if (ent_leaf >= 0)
					add_elem_combo_group(rows, plan, flags, g1, nf_leaf, ent_leaf, SIFT_PDIM_INT64, -1, 0, -1, 0, PAG_MAP_ROW_GROUPS, n_ent_dist > 0 ? ent_dist : NULL, n_ent_dist);
				if (mon_leaf >= 0)
					add_elem_combo_group(rows, plan, flags, g1, nf_leaf, mon_leaf, SIFT_PDIM_MONTH, -1, 0, -1, 0, PAG_MAP_ROW_GROUPS, dist, ndist);
				add_elem_combo_group(rows, plan, flags, g1, nf_leaf, -1, 0, -1, 0, -1, 0, PAG_MAP_GROUPS, dist, ndist);
				for (int j = before; j < plan->ncubes; j++)
					attach_elem_enum(rows, dicts, &plan->cube[j], g1);
			}
		}
	for (int k = 0; k < nelem && plan->ncubes < SIFT_PREAGG_MAX_CUBES; k++)
		if (is_primary_bucket_cube(rows, plan, k))
		{
			const uint8 flags = plan->cube[k].flags & SIFT_PCUBE_KIND;
			const int	el = plan->cube[k].dim_leaf[0];
			const uint8 ek = plan->cube[k].dim_kind[0];
			const int	g1 = rows->cols[el].group1;

			if (flags == SIFT_PCUBE_KIND)
				add_map_row_dim_cubes(rows, dicts, plan, flags, g1, nf_leaf, ent_leaf, mon_leaf, -1, 0,
									  cand_dims, cand_kinds, ncand,
									  ent_leaf >= 0 ? (n_ent_dist > 0 ? ent_dist : NULL) : dist,
									  ent_leaf >= 0 ? n_ent_dist : ndist);
			else if (flags == SIFT_PCUBE_ELEMENTS)
				add_map_row_dim_cubes(rows, dicts, plan, flags, g1, nf_leaf, ent_leaf, mon_leaf, el, ek,
									  cand_dims, cand_kinds, ncand,
									  ent_leaf >= 0 ? NULL : dist,
									  ent_leaf >= 0 ? 0 : ndist);
		}
	for (int k = 0; k < nelem && plan->ncubes < SIFT_PREAGG_MAX_CUBES; k++)
		if (is_primary_bucket_cube(rows, plan, k) && (plan->cube[k].flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_KIND && ent_leaf >= 0)
		{
			const int	el = plan->cube[k].dim_leaf[0];
			const int	g1 = rows->cols[el].group1;
			int			emitted = 0;

			for (int pass = 0; pass < 2 && emitted < 2 && plan->ncubes < SIFT_PREAGG_MAX_CUBES; pass++)
				for (int sec = 0; sec < rows->ncols && emitted < 2 && plan->ncubes < SIFT_PREAGG_MAX_CUBES; sec++)
				{
					int			dims[SIFT_PREAGG_MAX_DIMS];
					uint8		dkind[SIFT_PREAGG_MAX_DIMS];
					int			nd = 0;
					bool		hi_card;

					if (sec == el || rows->cols[sec].group1 != g1 || elem_cube_flags(rows, dicts, sec) != SIFT_PCUBE_KIND)
						continue;
					hi_card = dicts != NULL && dicts[sec] != NULL && dicts[sec]->n > SIFT_PAG_ENUM_SLOTS;
					if (hi_card != (pass == 0))
						continue;
					if (nd + 3 + (mon_leaf >= 0) > lengthof(dims))
						continue;
					dims[nd] = ent_leaf;
					dkind[nd++] = SIFT_PDIM_INT64;
					if (mon_leaf >= 0)
					{
						dims[nd] = mon_leaf;
						dkind[nd++] = SIFT_PDIM_MONTH;
					}
					dims[nd] = el;
					dkind[nd++] = SIFT_PDIM_DICT32;
					dims[nd] = sec;
					dkind[nd++] = SIFT_PDIM_DICT32;
					if (!cube_exists_group(rows, plan, SIFT_PCUBE_KIND, g1, dims, dkind, nd) &&
						joint_fits_group(rows, dicts, SIFT_PCUBE_KIND, g1, dims, dkind, nd, SIFT_PAG_DECLARED_GROUPS))
					{
						add_cube_group(rows, plan, SIFT_PCUBE_KIND, g1, dims, dkind, nd, SIFT_PAG_DECLARED_GROUPS, NULL, 0);
						attach_elem_enum(rows, dicts, &plan->cube[plan->ncubes - 1], g1);
						emitted++;
					}
				}
		}
	if (row_first < row_last)
	{
		for (int pass = 0; pass < 2; pass++)
			for (int k = 0; k < nelem && plan->ncubes < SIFT_PREAGG_MAX_CUBES; k++)
			{
				const uint8 kind = plan->cube[k].flags & SIFT_PCUBE_KIND;

				if (plan->cube[k].ndims != 1 || (plan->cube[k].bin_meas != 0) != (pass == 0))
					continue;
				if (kind == SIFT_PCUBE_ELEMENTS)
					add_map_row_cube(rows, dicts, plan, row_first, row_last, rank, k, dist, ndist);
				else if (kind == SIFT_PCUBE_KIND && nf_leaf >= 0)
					add_elem_combo(rows, plan, kind, nf_leaf, -1, 0, -1, 0, plan->cube[k].dim_leaf[0], plan->cube[k].dim_kind[0], PAG_MAP_GROUPS, dist, ndist);
			}
	}
	for (int tier = 0; tier < 4 && plan->ncubes < SIFT_PREAGG_MAX_CUBES; tier++)
		for (int k = 0; k < nelem && plan->ncubes < SIFT_PREAGG_MAX_CUBES; k++)
		{
			const SiftPreaggCubeDesc *cd = &plan->cube[k];
			const int	el = cd->dim_leaf[0];

			if ((cd->flags & SIFT_PCUBE_KIND) != SIFT_PCUBE_KIND || cd->ndims != 1 || cd->bin_meas == 0 ||
				cd->dim_kind[0] != SIFT_PDIM_DICT32 || (tier < 3 && is_primary_bucket_cube(rows, plan, k)) ||
				dicts == NULL || dicts[el] == NULL || dicts[el]->n > 8)
				continue;
			if (tier == 0 && ent_leaf >= 0 && mon_leaf >= 0)
				add_elem_combo(rows, plan, SIFT_PCUBE_KIND, nf_leaf, ent_leaf, SIFT_PDIM_INT64, mon_leaf, SIFT_PDIM_MONTH, el, SIFT_PDIM_DICT32, PAG_MAP_ROW_GROUPS, NULL, 0);
			else if (tier == 1 && ent_leaf >= 0)
				add_elem_combo(rows, plan, SIFT_PCUBE_KIND, nf_leaf, ent_leaf, SIFT_PDIM_INT64, -1, 0, el, SIFT_PDIM_DICT32, PAG_MAP_ROW_GROUPS, NULL, 0);
			else if (tier == 2 && mon_leaf >= 0)
				add_elem_combo(rows, plan, SIFT_PCUBE_KIND, nf_leaf, mon_leaf, SIFT_PDIM_MONTH, -1, 0, el, SIFT_PDIM_DICT32, PAG_MAP_ROW_GROUPS, NULL, 0);
			else if (tier == 3)
				add_map_row_dim_cubes(rows, dicts, plan, SIFT_PCUBE_KIND, rows->cols[el].group1, nf_leaf, ent_leaf, mon_leaf,
									  el, SIFT_PDIM_DICT32, cand_dims, cand_kinds, ncand, NULL, 0);
		}
}
