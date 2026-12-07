/*
 * col/f2/preagg/plan.c - choosing the cubes of a Format 2 part.
 */
/* check-memory: allow-allocs the columns and sampled groups of a part, once per plan */
#include "core/host.h"

#include "col/api/leaf.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/elem.h"
#include "core/hash.h"
#include "port/pg_bitutils.h"

#define PAG_AUTO_DIM_MAX_CARD	256		/* a column of at most this many distinct values is a dimension */
#define PAG_AUTO_DIST_MAX_CARD	4096	/* ... and of at most this many is one whose distinct values a cube counts */
#define PAG_AUTO_GROUPS			512		/* the most cells a cube of a granule has: a dimension and its NULL group, or the product of the dimensions of the joint cube */
#define PAG_AUTO_CELL_BYTES		65536	/* ... and the most bytes of them: the budget of SIFT_PAG_BUDGET_PERCENT would leave the cube out of most granules otherwise */
#define PAG_SPARSE_PERCENT		2		/* a column that has a value in at most this share of its rows (a soft-delete stamp) is a dimension of whether it has one, whatever the distinct values a part samples */
#define PAG_SAMPLE_ROWS			16384
#define PAG_ROW_CAND_CAP		8		/* top low-cardinality row dims passed to elem.c for map/list row-dim cubes */

/* ---- which cubes ---- */

typedef struct ColInfo
{
	bool		numeric;		/* a measure */
	bool		dim;
	bool		dist;
	bool		chosen;			/* a dimension of the cubes: a column that is not is the better one to count the distinct values of */
	SiftPreaggDimKind dkind;
	SiftPreaggMeasKind mkind;
	uint32		card;
} ColInfo;

static bool
col_plain(const SiftColIn *c)
{
	return c->group1 == 0 && !c->astext && c->hint != SIFT_CHINT_LIST && c->hint != SIFT_CHINT_KEY_PRESENT && c->hint != SIFT_CHINT_DOC_PRESENT;
}

/* The rows of the sample of the column (every step-th) and those of them that are not NULL */
static uint32
sample_nonnull(const SiftColIn *col, int n, uint32 *sampled)
{
	const int	step = Max(1, n / PAG_SAMPLE_ROWS);
	uint32		nonnull = 0;

	*sampled = 0;
	for (int r = 0; r < n; r += step)
	{
		*sampled += 1;
		nonnull += col->isnull == NULL || !col->isnull[r];
	}
	return nonnull;
}

/* The distinct values of a sample of the column, at most cap + 1 */
uint32
sift_pag_sample_distinct(const SiftColIn *col, int n, uint32 cap)
{
	const uint32 size = pg_nextpower2_32(cap * 4);
	const int	step = Max(1, n / PAG_SAMPLE_ROWS);
	int64	   *vals = palloc(size * sizeof(int64));
	bool	   *used = palloc0(size);
	uint32		nd = 0;

	for (int r = 0; r < n && nd <= cap; r += step)
	{
		uint32		h;

		if (col->isnull != NULL && col->isnull[r])
			continue;
		h = (uint32) sift_fmix64((uint64) col->i[r]) & (size - 1);
		while (used[h] && vals[h] != col->i[r])
			h = (h + 1) & (size - 1);
		if (!used[h])
		{
			used[h] = true;
			vals[h] = col->i[r];
			nd++;
		}
	}
	pfree(vals);
	pfree(used);
	return nd;
}

bool
sift_pag_dict_codes_kept(const SiftColIn *c, const SiftDictEnc *d)
{
	return d != NULL && (c->dcode != NULL || c->pdict != NULL || d->row_codes != NULL);
}

static void
sample_astext_tags(const SiftColIn *col, int n, uint32 *nonnull_out, uint32 *bad_tag_out)
{
	const int	step = Max(1, n / PAG_SAMPLE_ROWS);
	uint32		nonnull = 0,
				bad = 0;

	for (int r = 0; r < n; r += step)
	{
		if (col->isnull != NULL && col->isnull[r])
			continue;
		nonnull++;
		if (col->tag != NULL && col->tag[r] != 0 && col->tag[r] != SIFT_COLTAG_JNULL)
			bad++;
	}
	*nonnull_out = nonnull;
	*bad_tag_out = bad;
}

static void
col_info(const SiftRows *rows, const SiftDictEnc *const *dicts, int c, ColInfo *ci)
{
	const SiftColIn *col = &rows->cols[c];
	const bool	astext_str = col->group1 == 0 && col->kind == SIFT_CELL_STR && col->astext &&
		col->hint == SIFT_CHINT_AUTO && col->promo == NULL;
	uint32		ax_nonnull = 0,
				ax_bad = 0;

	*ci = (ColInfo) {0};
	if (!col_plain(col) && !astext_str)
		return;
	if (astext_str)
	{
		sample_astext_tags(col, rows->nrows, &ax_nonnull, &ax_bad);
		if (ax_bad * 20 > Max(ax_nonnull, UINT32_C(1)))
			return;
	}
	if (col->kind == SIFT_CELL_INT && col->hint != SIFT_CHINT_NUM128)
	{
		const bool	num = col->hint == SIFT_CHINT_NUM64;
		uint32		nd, sampled, nonnull;
		bool		sparse;

		ci->numeric = !(col->key_leaf && col->hint == SIFT_CHINT_BOOL);
		ci->mkind   = num ? SIFT_PMEAS_NUM64 : SIFT_PMEAS_INT64;
		nd      = sift_pag_sample_distinct(col, rows->nrows, PAG_AUTO_DIST_MAX_CARD);
		nonnull = sample_nonnull(col, rows->nrows, &sampled);
		sparse  = nonnull > 0 && (uint64) nonnull * 100 <= (uint64) sampled * PAG_SPARSE_PERCENT;
		ci->card = nd;
		ci->dkind = SIFT_PDIM_INT64;
		ci->dim = !num && nd > 0 && nd <= PAG_AUTO_DIM_MAX_CARD;
		if (!num && sparse)
		{
			ci->dkind = SIFT_PDIM_NULLFLAG;
			ci->card = 2;
			ci->dim = true;
		}
		ci->dist = !num && nd > 0 && nd <= PAG_AUTO_DIST_MAX_CARD;
	}
	else if (col->kind == SIFT_CELL_F8)
	{
		ci->numeric = true;
		ci->mkind = SIFT_PMEAS_F8;
	}
	else if (col->kind == SIFT_CELL_STR && col->hint == SIFT_CHINT_AUTO && dicts != NULL && sift_pag_dict_codes_kept(col, dicts[c]))
	{
		ci->card = dicts[c]->n;
		ci->dkind = SIFT_PDIM_DICT32;
		ci->dim = ci->card > 0 && ci->card <= PAG_AUTO_DIM_MAX_CARD;
		ci->dist = (!astext_str || ax_bad == 0) && ci->card > 0 && ci->card <= SIFT_PAG_DIST_BM_BITS;
	}
}

/* The row r of a column as a group key: the code of the dictionary of a string, NULL as -1, whether it has a value for a NULL flag */
int64
sift_pag_plan_key(const SiftColIn *col, const SiftDictEnc *dict, SiftPreaggDimKind kind, int r)
{
	if (kind == SIFT_PDIM_NULLFLAG)
		return col->isnull == NULL || !col->isnull[r];
	if (col->isnull != NULL && col->isnull[r])
		return -1;
	if (kind == SIFT_PDIM_MONTH)
		return (col->i[r] < SIFT_PAG_MONTH_DAY_MIN || col->i[r] > SIFT_PAG_MONTH_DAY_MAX) ? PG_INT64_MIN : (int64) sift_pag_date_month((int32) col->i[r]);
	return col->kind == SIFT_CELL_STR ? (int64) (col->dcode != NULL ? col->dcode[r] : dict->row_codes[r]) : col->i[r];
}

static bool
groups_fit(const SiftRows *rows, const SiftDictEnc *const *dicts, const ColInfo *ci, const int *cols, int n,
           const int *gstart, int ng, uint32 limit)
{
	const uint32 size = pg_nextpower2_32((limit + 1) * 2);
	uint64	   *seen = palloc(size * sizeof(uint64));
	const int	nsample = Min(ng, 4);
	bool		fits = true;

	for (int i = 0; i < nsample && fits; i++)
	{
		int			g = (int64) i * (ng - 1) / Max(nsample - 1, 1);
		uint32		groups = 0;

		memset(seen, 0, size * sizeof(uint64));
		for (int r = gstart[g]; r < gstart[g + 1] && groups <= limit; r++)
		{
			uint64		h = 0;
			uint32		at;

			for (int k = 0; k < n; k++)
				h = sift_fmix64(h ^ (uint64) sift_pag_plan_key(&rows->cols[cols[k]], dicts != NULL ? dicts[cols[k]] : NULL, ci[cols[k]].dkind, r)) + k;
			h |= 1;
			for (at = (uint32) h & (size - 1); seen[at] != 0 && seen[at] != h; at = (at + 1) & (size - 1))
				;
			groups += seen[at] == 0;
			seen[at] = h;
		}
		fits = groups <= limit;
	}
	pfree(seen);
	return fits;
}

static void
cube_measures(SiftPreaggCubeDesc *cd, const ColInfo *ci, int nc, const int *dims, int ndims)
{
	for (int pass = 0; pass < 2; pass++)
		for (int c = 0; c < nc && cd->nmeasures < SIFT_PREAGG_MAX_MEAS; c++)
		{
			bool		is_dim = false;

			for (int i = 0; i < ndims; i++)
				is_dim |= dims[i] == c;
			if (!ci[c].numeric || is_dim != (pass == 1))
				continue;
			cd->meas_leaf[cd->nmeasures] = (uint16) c;
			cd->meas_kind[cd->nmeasures++] = (uint8) ci[c].mkind;
		}
}

static SiftPreaggCubeDesc
cube_desc(const ColInfo *ci, int nc, const int *dims, int ndims, const int *dist, int ndist)
{
	SiftPreaggCubeDesc cd = {.ndims = (uint8) ndims};

	for (int i = 0; i < ndims; i++)
	{
		cd.dim_leaf[i] = (uint16) dims[i];
		cd.dim_kind[i] = (uint8) ci[dims[i]].dkind;
	}
	cube_measures(&cd, ci, nc, dims, ndims);
	for (int i = 0; i < ndist; i++)
		cd.dist_leaf[cd.ndistinct++] = (uint16) dist[i];
	return cd;
}

static uint32
cell_bytes_bound(const SiftPreaggCubeDesc *cd)
{
	return sizeof(SiftPreaggGroupHdr) + cd->nmeasures * sizeof(SiftPreaggMeasure) + cd->ndistinct * sizeof(SiftPreaggDistRef);
}

static uint32
auto_groups(const SiftPreaggCubeDesc *cd)
{
	return cd->ndims == 0 ? 1 : Min(PAG_AUTO_GROUPS, PAG_AUTO_CELL_BYTES / cell_bytes_bound(cd));
}

static void
add_cube(SiftPreaggPlan *plan, const ColInfo *ci, int nc, const int *dims, int ndims, const int *dist, int ndist, bool automatic)
{
	SiftPreaggCubeDesc cd = cube_desc(ci, nc, dims, ndims, dist, ndist);

	Assert(plan->ncubes < lengthof(plan->cube));
	cd.max_groups_per_gran = automatic ? auto_groups(&cd) : SIFT_PAG_DECLARED_GROUPS;
	plan->cube[plan->ncubes++] = cd;
}

static int
card_cmp(const void *a, const void *b, void *arg)
{
	const ColInfo *ci = arg;
	const int	x = *(const int *) a,
				y = *(const int *) b;

	if (ci[x].chosen != ci[y].chosen)
		return ci[x].chosen ? 1 : -1;
	return ci[x].card != ci[y].card ? (ci[x].card < ci[y].card ? -1 : 1) : x - y;
}

/* The columns of ci that are flagged by pick, the least card first, at most max */
static int
ranked(const ColInfo *ci, int nc, bool dims, int max, int *out)
{
	int			n = 0;

	for (int c = 0; c < nc; c++)
		if (dims ? ci[c].dim : ci[c].dist)
			out[n++] = c;
	qsort_arg(out, n, sizeof(int), card_cmp, (void *) ci);
	return Min(n, max);
}

static bool
listed(const int *v, int n, int leaf)
{
	for (int i = 0; i < n; i++)
		if (v[i] == leaf)
			return true;
	return false;
}

/* The declared dimensions this part can hold (an integer, or a string it keeps a dictionary of: not a scaled numeric) */
static int
declared_dims(const SiftPreaggDecl *dc, const ColInfo *ci, int nc, int *dims)
{
	int			n = 0;

	for (int i = 0; i < dc->ndims; i++)
		if (dc->dim[i] < nc && ci[dc->dim[i]].dkind != 0 && ci[dc->dim[i]].mkind != SIFT_PMEAS_NUM64)
			dims[n++] = dc->dim[i];
	return n;
}

/* The cubes of a declaration: all the rows, each declared dimension, remaining paths cubes, and the dimensions together when the groups of the sampled granules fit */
static void
plan_declared(const SiftRows *rows, const SiftDictEnc *const *dicts, ColInfo *ci, int *dims, const int *gstart, int ng, SiftPreaggPlan *plan,
			  const int *edist, int nedist, int *row_first, int *row_last)
{
	const SiftPreaggDecl *dc = rows->preagg_decl;
	const int	nc = rows->ncols;
	int			nd;

	for (int c = 0; c < nc && dc->nmeas > 0; c++)
		ci[c].numeric &= listed(dc->meas, dc->nmeas, c);
	nd = declared_dims(dc, ci, nc, dims);
	if (plan->ncubes < SIFT_PREAGG_MAX_CUBES)
		add_cube(plan, ci, nc, dims, 0, NULL, 0, false);
	*row_first = plan->ncubes;
	for (int i = 0; i < nd && plan->ncubes < SIFT_PREAGG_MAX_CUBES; i++)
		add_cube(plan, ci, nc, &dims[i], 1, NULL, 0, false);
	*row_last = plan->ncubes;
	sift_pag_add_elem_cubes(rows, dicts, plan, edist, nedist, false);
	if (nd > 1 && plan->ncubes < SIFT_PREAGG_MAX_CUBES && groups_fit(rows, dicts, ci, dims, nd, gstart, ng, SIFT_PAG_DECLARED_GROUPS))
		add_cube(plan, ci, nc, dims, nd, NULL, 0, false);
}

/* Limit the additional cells of an automatic joint cube with path dimensions to one page per granule. */
static void
plan_joint(const SiftRows *rows, const SiftDictEnc *const *dicts, const ColInfo *ci, const int *dims, int nd, const int *gstart, int ng, SiftPreaggPlan *plan)
{
	int			joint[SIFT_PREAGG_MAX_DIMS];
	int			nplain = 0,
				plain = 0;

	for (int i = 0; i < nd; i++)
		nplain += !rows->cols[dims[i]].key_leaf;
	for (int i = 0, path = nplain; i < nd; i++)
	{
		const int at = rows->cols[dims[i]].key_leaf ? path++ : plain++;

		joint[at] = dims[i];
	}
	for (int n = nd; n > 1; n--)
	{
		SiftPreaggCubeDesc cd = cube_desc(ci, rows->ncols, joint, n, NULL, 0);

		cd.max_groups_per_gran = auto_groups(&cd);
		if (n > nplain)
			cd.max_groups_per_gran = Min(cd.max_groups_per_gran, BLCKSZ / cell_bytes_bound(&cd));
		if (groups_fit(rows, dicts, ci, joint, n, gstart, ng, cd.max_groups_per_gran))
		{
			Assert(plan->ncubes < lengthof(plan->cube));
			plan->cube[plan->ncubes++] = cd;
			return;
		}
	}
}

static int
bucket_dist(const SiftRows *rows, const ColInfo *ci, int nc, const int *gstart, int ng, int *dist)
{
	int			nedist = 0;
	int		   *cand;
	int			ncand;

	if (rows->preagg_decl == NULL || rows->preagg_decl->nbuckets <= 0)
		return 0;
	if (rows->nsort > 0 && rows->sort_cols != NULL && ng > 0)
	{
		const int	c = rows->sort_cols[0];
		const SiftColIn *col = c < nc ? &rows->cols[c] : NULL;

		if (col != NULL && col_plain(col) &&
			((col->kind == SIFT_CELL_INT && col->hint != SIFT_CHINT_NUM64 && col->hint != SIFT_CHINT_NUM128 &&
			  ci[c].dkind != SIFT_PDIM_NULLFLAG) ||
			 (col->kind == SIFT_CELL_STR && ci[c].dist)))
		{
			SiftColIn	slice = *col;
			bool		ok = true;

			if (col->kind == SIFT_CELL_INT)
			{
				slice.i += gstart[0];
				if (slice.isnull != NULL)
					slice.isnull += gstart[0];
				ok = sift_pag_sample_distinct(&slice, gstart[1] - gstart[0], SIFT_PAG_DIST_LIST_MAX) <= SIFT_PAG_DIST_LIST_MAX;
			}
			if (ok)
				dist[nedist++] = c;
		}
	}
	cand = palloc(Max(nc, 1) * sizeof(int));
	ncand = ranked(ci, nc, false, nc, cand);
	for (int i = 0; i < ncand && nedist < 2; i++)
		if (ci[cand[i]].dkind != SIFT_PDIM_NULLFLAG && !listed(dist, nedist, cand[i]))
			dist[nedist++] = cand[i];
	pfree(cand);
	for (int c = 0; c < nc && nedist < 2 && ng > 0; c++)
	{
		const SiftColIn *col = &rows->cols[c];

		if (col_plain(col) && col->kind == SIFT_CELL_INT && col->hint != SIFT_CHINT_NUM64 && col->hint != SIFT_CHINT_NUM128 &&
			ci[c].dkind != SIFT_PDIM_NULLFLAG && !listed(dist, nedist, c))
		{
			SiftColIn	slice = *col;

			slice.i += gstart[0];
			if (slice.isnull != NULL)
				slice.isnull += gstart[0];
			if (sift_pag_sample_distinct(&slice, gstart[1] - gstart[0], SIFT_PAG_DIST_LIST_MAX) <= SIFT_PAG_DIST_LIST_MAX)
				dist[nedist++] = c;
		}
	}
	return nedist;
}

int
sift_pag_derived_dist(const SiftRows *rows, const SiftDictEnc *const *dicts, int ncols, int *dist)
{
	ColInfo    *info = palloc0_array(ColInfo, ncols);
	int			dir[2] = {0, rows->nrows};
	int			n;

	for (int c = 0; c < ncols; c++)
		col_info(rows, dicts, c, &info[c]);
	n = bucket_dist(rows, info, ncols, dir, 1, dist);
	pfree(info);
	return n;
}

static bool
plan_rows(const SiftRows *rows, const SiftDictEnc *const *dicts, const int *gstart, int ng, SiftPreaggPlan *plan)
{
	const int	nc = rows->ncols;
	ColInfo    *ci = palloc0(Max(nc, 1) * sizeof(ColInfo));
	int		   *dims = palloc(Max(nc, 1) * sizeof(int)),
			   *dist = palloc(Max(nc, 1) * sizeof(int)),
			   *edist = palloc(Max(nc, 1) * sizeof(int));
	int			nd,
				ndist,
				nedist,
				row_first = 0,
				row_last = 0,
				ncand = 0;
	int			cand_dims[PAG_ROW_CAND_CAP] = {0};
	uint8		cand_kinds[PAG_ROW_CAND_CAP] = {0};
	uint32		map_rank[SIFT_PREAGG_MAX_CUBES];

	*plan = (SiftPreaggPlan) {.ncols = nc};
	for (int c = 0; c < nc; c++)
		col_info(rows, dicts, c, &ci[c]);
	nedist = bucket_dist(rows, ci, nc, gstart, ng, edist);
	sift_pag_add_elem_cubes(rows, dicts, plan, edist, nedist, true);
	if (rows->preagg_decl != NULL && rows->preagg_decl->ndims > 0)
	{
		plan_declared(rows, dicts, ci, dims, gstart, ng, plan, edist, nedist, &row_first, &row_last);
		for (int k = row_first; k < row_last && ncand < PAG_ROW_CAND_CAP; k++)
			if (plan->cube[k].ndims == 1 && plan->cube[k].dim_kind[0] != SIFT_PDIM_NULLFLAG)
			{
				cand_dims[ncand] = plan->cube[k].dim_leaf[0];
				cand_kinds[ncand++] = plan->cube[k].dim_kind[0];
			}
	}
	else
	{
		const int	ent_col = rows->nsort > 0 && rows->sort_cols != NULL ? rows->sort_cols[0] : -1;
		const int	mon_col = rows->time_cols[0] - 1;
		int			kept = 0;

		sift_pag_add_elem_cubes(rows, dicts, plan, edist, nedist, false);
		nd = ranked(ci, nc, true, nc, dims);
		for (int i = 0; i < nd && ncand < PAG_ROW_CAND_CAP; i++)
		{
			const int	c = dims[i];
			const SiftColIn *col = &rows->cols[c];
			const bool	is_key = col->kind == SIFT_CELL_INT && col->hint == SIFT_CHINT_AUTO && !col->astext &&
				(c == ent_col || c == mon_col);

			if (ci[c].card > 1 && ci[c].card < (uint32) rows->nrows && ci[c].dkind != SIFT_PDIM_NULLFLAG && !is_key)
			{
				cand_dims[ncand] = c;
				cand_kinds[ncand++] = (uint8) ci[c].dkind;
			}
		}
		ndist = ranked(ci, nc, false, SIFT_PREAGG_MAX_DIST, dist);

		for (int i = 0; i < nd && kept < SIFT_PREAGG_MAX_DIMS; i++)
		{
			int			c = dims[i];
			SiftPreaggCubeDesc cd = cube_desc(ci, nc, &c, 1, dist, ndist);
			uint32		groups = auto_groups(&cd);

			if (ci[c].card + 1 > groups && !groups_fit(rows, dicts, ci, &c, 1, gstart, ng, groups))
				continue;
			ci[c].chosen = true;
			dims[kept++] = c;
		}
		nd = kept;
		ndist = ranked(ci, nc, false, SIFT_PREAGG_MAX_DIST, dist);
		if (plan->ncubes < SIFT_PREAGG_MAX_CUBES)
			add_cube(plan, ci, nc, dims, 0, dist, ndist, true);
		row_first = plan->ncubes;
		for (int i = 0; i < nd && plan->ncubes < SIFT_PREAGG_MAX_CUBES; i++)
			add_cube(plan, ci, nc, &dims[i], 1, dist, ndist, true);
		row_last = plan->ncubes;
		if (plan->ncubes < SIFT_PREAGG_MAX_CUBES)
			plan_joint(rows, dicts, ci, dims, nd, gstart, ng, plan);
	}
	for (int k = 0; k < plan->ncubes; k++)
		map_rank[k] = UINT32_MAX;
	for (int k = row_first; k < row_last; k++)
	{
		const SiftPreaggCubeDesc *row = &plan->cube[k];

		map_rank[k] = row->ndims != 1 ? UINT32_MAX : row->dim_kind[0] == SIFT_PDIM_NULLFLAG ? 0 : ci[row->dim_leaf[0]].card + 1;
	}
	sift_pag_add_map_row_cubes(rows, dicts, plan, row_first, row_last, map_rank, cand_dims, cand_kinds, ncand, edist, nedist);
	for (int k = 0; k < plan->ncubes; k++)
		plan->exempt |= (uint64) sift_preagg_cube_declared(rows->preagg_decl, &plan->cube[k]) << k;
	pfree(ci);
	pfree(dims);
	pfree(dist);
	pfree(edist);
	return plan->ncubes > 1 || (plan->ncubes == 1 && (plan->cube[0].ndims > 0 || plan->cube[0].nmeasures > 0 || plan->cube[0].ndistinct > 0));
}

/* The column holds what a cube reads of it as this kind: the codes of a string in the dictionary of the part, an integer, or a float */
static bool
leaf_holds(const SiftRows *rows, const SiftDictEnc *const *dicts, int leaf, bool str, bool flt)
{
	const SiftColIn *c = leaf < rows->ncols ? &rows->cols[leaf] : NULL;

	if (c == NULL)
		return false;
	if (str)
		return c->kind == SIFT_CELL_STR && dicts != NULL && sift_pag_dict_codes_kept(c, dicts[leaf]);
	return c->kind == (flt ? SIFT_CELL_F8 : SIFT_CELL_INT);
}

/* Every cube of the plan reads columns these rows hold as it reads them: the plan made from the rows of another part can be this part's */
static bool
plan_holds(const SiftRows *rows, const SiftDictEnc *const *dicts, const SiftPreaggPlan *plan)
{
	for (int k = 0; k < plan->ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &plan->cube[k];

		for (int d = 0; d < cd->ndims; d++)
		{
			if (cd->dim_kind[d] == SIFT_PDIM_NULLFLAG)
				continue;
			if (!leaf_holds(rows, dicts, cd->dim_leaf[d], cd->dim_kind[d] == SIFT_PDIM_DICT32, false))
				return false;
			if (cd->dim_kind[d] == SIFT_PDIM_MONTH &&
				(rows->cols[cd->dim_leaf[d]].hint != SIFT_CHINT_AUTO || rows->cols[cd->dim_leaf[d]].astext || rows->cols[cd->dim_leaf[d]].group1 != 0))
				return false;
		}
		for (int m = 0; m < cd->nmeasures; m++)
			if (!leaf_holds(rows, dicts, cd->meas_leaf[m], false, cd->meas_kind[m] >= SIFT_PMEAS_F4))
				return false;
		for (int d = 0; d < cd->ndistinct; d++)
		{
			const int	leaf = cd->dist_leaf[d];
			const bool	is_str = leaf < rows->ncols && rows->cols[leaf].kind == SIFT_CELL_STR;

			if (!leaf_holds(rows, dicts, leaf, is_str, false) || (is_str && dicts[leaf]->n > SIFT_PAG_DIST_BM_BITS))
				return false;
		}
		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) &&
			(!leaf_holds(rows, dicts, cd->enum_leaf, true, false) || dicts[cd->enum_leaf]->n > SIFT_PAG_ENUM_SLOTS))
			return false;
	}
	return true;
}

bool
sift_preagg_v2_plan(const SiftRows *rows, const SiftDictEnc *const *dicts, const int *gstart, int ng, SiftPreaggPlan *plan)
{
	SiftPreaggShare *share = rows->preagg_share;

	if (share == NULL)
		return plan_rows(rows, dicts, gstart, ng, plan);
	if (!share->planned)
	{
		share->has_plan = plan_rows(rows, dicts, gstart, ng, &share->plan);
		share->planned = true;
	}
	if (!share->has_plan || !plan_holds(rows, dicts, &share->plan))
		return plan_rows(rows, dicts, gstart, ng, plan);
	*plan = share->plan;
	return true;
}
