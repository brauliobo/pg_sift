/*
 * col/f2/proj/agg.c - the cube of a SIFT_PROJ_AGG projection: the groups of the rows of one base part, each with the rows it has and the state of each measure (count, a sum of 128 bits and
 * the values it is of, a minimum, a maximum). Rows are added and taken away exactly (counts and sums are integers), the cells of a stored part are absorbed into the cube of a query that groups by
 * a subset of the columns or by a coarser date_trunc, and the groups are written back as the rows of a part. A sum of floating point values is never kept (the spec refuses it), so every
 * answer a cube gives is the one stock PostgreSQL gives.
 */
#include "core/host.h"

#include <math.h>

#include "col/f2/agg/proj/pred.h"
#include "col/f2/proj/proj.h"
#include "core/int128.h"
#include "core/memtrack.h"

/* Where the stored columns of a measure are in the layout of the part a row is absorbed from: found once for the layout, not for each row */
typedef struct StoredCols
{
	const SiftProjSpec *src;
	const SiftProjLayoutCol *layout;
	int			nlayout;
	int			rows;
	int			at[SIFT_PROJ_MAX_COLS][3];	/* per measure of src: the count, the sum's high, low and non-null count, or the extreme */
} StoredCols;

struct SiftProjCube
{
	MemoryContext cx;			/* everything of the cube, whatever context its caller is in */
	SiftProjSpec spec;
	const SiftProjColumns *cols;
	uint64		ngroups;		/* in g, dead ones (rows 0) included until settle */
	uint64		cap;
	SiftProjGroup **g;
	MemoryContext groups;
	Size		group_bytes,
				key_bytes;
	const SiftProjPred *filters[SIFT_PROJ_MAX_COLS];
	uint64	   *hash;
	uint64	   *tab;			/* index into g + 1, 0: empty */
	uint64		tabcap;
	SiftStrArena strs;			/* the bytes of the strings of the keys */
	bool		settled;		/* no group has lost its last row since settle ran */
	StoredCols	stored_cols;
	SiftCell   *scratch;		/* a row of the relation (one cell per column) the filters of stored rows are tested on */
};

static uint64
mix(uint64 h, const void *p, size_t n)
{
	const unsigned char *b = p;

	for (size_t i = 0; i < n; i++)
		h = (h ^ b[i]) * UINT64CONST(1099511628211);
	return h;
}

static SiftCellKind
key_kind(const SiftProjSpec *s, const SiftProjColumns *cols, int i)
{
	return s->key[i].fn == SPF_TRUNC ? SIFT_CELL_INT : cols->col[s->key[i].leaf].kind;
}

static uint64
hash_key(const SiftProjSpec *s, const SiftProjColumns *cols, const SiftCell *key)
{
	uint64		h = UINT64CONST(14695981039346656037);

	for (int i = 0; i < s->nkeys; i++)
	{
		uint8		isnull = key[i].isnull;

		h = mix(h, &isnull, 1);
		if (isnull)
			continue;
		switch (key_kind(s, cols, i))
		{
			case SIFT_CELL_STR:
				h = mix(h, &key[i].slen, sizeof(uint32));
				if (key[i].slen > 0)
					h = mix(h, key[i].s, key[i].slen);
				break;
			case SIFT_CELL_F8:
				{
					uint64		bits;

					if (isnan(key[i].f))
						bits = UINT64CONST(0x7ff8000000000000);
					else
					{
						double		v = key[i].f == 0.0 ? 0.0 : key[i].f;

						memcpy(&bits, &v, sizeof(bits));
					}
					h = mix(h, &bits, sizeof(bits));
				}
				break;
			case SIFT_CELL_INT:
				h = mix(h, &key[i].i, sizeof(int64));
				break;
		}
	}
	return h;
}

static int
cell_cmp(SiftCellKind kind, const SiftCell *a, const SiftCell *b)
{
	if (a->isnull || b->isnull)
		return a->isnull == b->isnull ? 0 : (a->isnull ? 1 : -1);
	switch (kind)
	{
		case SIFT_CELL_STR:
			{
				uint32		n = Min(a->slen, b->slen);
				int			c = n > 0 ? memcmp(a->s, b->s, n) : 0;

				return c != 0 ? c : (a->slen < b->slen ? -1 : a->slen > b->slen);
			}
		case SIFT_CELL_F8:
			if (isnan(a->f))
				return isnan(b->f) ? 0 : 1;
			return isnan(b->f) ? -1 : (a->f < b->f ? -1 : a->f > b->f);
		case SIFT_CELL_INT:
			return a->i < b->i ? -1 : a->i > b->i;
	}
	return 0;
}

static bool
key_equal(const SiftProjSpec *s, const SiftProjColumns *cols, const SiftCell *a, const SiftCell *b)
{
	for (int i = 0; i < s->nkeys; i++)
		if (cell_cmp(key_kind(s, cols, i), &a[i], &b[i]) != 0)
			return false;
	return true;
}

SiftProjCube *
sift_proj_cube_new(const SiftProjSpec *s, const SiftProjColumns *cols)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift proj cube");
	SiftProjCube *c = MemoryContextAllocZero(cx, sizeof(SiftProjCube));

	c->cx = cx;
	c->spec = *s;
	c->cols = cols;
	c->settled = true;
	c->key_bytes = sizeof(SiftProjGroup) + s->nkeys * sizeof(SiftCell);
	c->group_bytes = c->key_bytes + _Alignof(SiftProjMState) - 1 + s->nmeas * sizeof(SiftProjMState);
	c->groups = SlabContextCreate(cx, "sift projection groups", SLAB_DEFAULT_BLOCK_SIZE, c->group_bytes);
	for (int i = 0; i < s->nmeas; i++)
		c->filters[i] = sift_proj_compile_preds(cx, c->spec.meas[i].filter, c->spec.meas[i].nfilter);
	sift_str_arena_init(&c->strs, cx);
	return c;
}

static void
rehash(SiftProjCube *c, uint64 tabcap)
{
	/* check-memory: allow bounded by caller work_mem or maintenance_work_mem budget */
	uint64	   *tab = MemoryContextAllocHuge(c->cx, (Size) tabcap * sizeof(*tab));

	memset(tab, 0, (Size) tabcap * sizeof(*tab));
	for (uint64 i = 0; i < c->ngroups; i++)
	{
		uint64		at = c->hash[i] & (tabcap - 1);

		while (tab[at] != 0)
			at = (at + 1) & (tabcap - 1);
		tab[at] = i + 1;
	}
	if (c->tab != NULL)
		pfree(c->tab);
	c->tab = tab;
	c->tabcap = tabcap;
}

static SiftProjGroup *
group_for(SiftProjCube *c, const SiftCell *key)
{
	uint64		h = hash_key(&c->spec, c->cols, key);
	uint64		at;
	SiftProjGroup *g;

	if (c->tab == NULL)
		rehash(c, 64);
	at = h & (c->tabcap - 1);
	for (; c->tab[at] != 0; at = (at + 1) & (c->tabcap - 1))
		if (c->hash[c->tab[at] - 1] == h && key_equal(&c->spec, c->cols, c->g[c->tab[at] - 1]->key, key))
			return c->g[c->tab[at] - 1];
	if (c->ngroups == c->cap)
	{
		const uint64 cap = c->cap == 0 ? 64 : c->cap * 2;

		/* check-memory: allow bounded by caller work_mem or maintenance_work_mem budget */
		c->g = c->g == NULL ? MemoryContextAllocHuge(c->cx, (Size) cap * sizeof(SiftProjGroup *)) : repalloc_huge(c->g, (Size) cap * sizeof(SiftProjGroup *));
		/* check-memory: allow bounded by caller work_mem or maintenance_work_mem budget */
		c->hash = c->hash == NULL ? MemoryContextAllocHuge(c->cx, (Size) cap * sizeof(uint64)) : repalloc_huge(c->hash, (Size) cap * sizeof(uint64));
		c->cap = cap;
	}
	if ((c->ngroups + 1) * 2 > c->tabcap)
	{
		rehash(c, c->tabcap * 2);
		for (at = h & (c->tabcap - 1); c->tab[at] != 0; at = (at + 1) & (c->tabcap - 1))
			;
	}
	g = c->g[c->ngroups] = MemoryContextAllocZero(c->groups, c->group_bytes);
	g->key = (SiftCell *) (g + 1);
	memcpy(g->key, key, c->spec.nkeys * sizeof(SiftCell));
	for (int i = 0; i < c->spec.nkeys; i++)
		if (!key[i].isnull && key_kind(&c->spec, c->cols, i) == SIFT_CELL_STR && key[i].s != NULL)
			g->key[i].s = sift_str_arena_copy(&c->strs, key[i].s, key[i].slen);
	g->st = (SiftProjMState *) TYPEALIGN(_Alignof(SiftProjMState), (uintptr_t) g + c->key_bytes);
	c->hash[c->ngroups] = h;
	c->tab[at] = ++c->ngroups;
	return g;
}

/* PostgreSQL's order of float8: NaN is greater than every number and equal to itself */
static bool
f8_less(double a, double b)
{
	return isnan(b) ? !isnan(a) : (!isnan(a) && a < b);
}

static void
take_extreme(SiftProjMState *st, SiftCellKind kind, bool is_min, bool has, int64 i, double f)
{
	bool		better;

	if (!has)
		return;
	if (!st->has)
		better = true;
	else if (kind == SIFT_CELL_F8)
		better = is_min ? f8_less(f, st->mf) : f8_less(st->mf, f);
	else
		better = is_min ? i < st->mi : i > st->mi;
	if (better)
	{
		st->has = true;
		st->mi = i;
		st->mf = f;
	}
}

bool
sift_proj_spec_preds_pass(const SiftProjSpecPred *p, int n, const SiftCell *row)
{
	for (int i = 0; i < n; i++)
	{
		SiftProjConst vals[SIFT_PROJ_PRED_VALS];
		SiftProjPred pred;

		sift_proj_pred_of_spec(&p[i], vals, &pred);
		if (!sift_proj_pred_pass(&pred, row))
			return false;
	}
	return true;
}

static void
measure_add(SiftProjMState *st, const SiftProjMeasure *m, const SiftProjColumns *cols, const SiftProjPred *filters, const SiftCell *row, int sign)
{
	const SiftCell *x = m->leaf >= 0 ? &row[m->leaf] : NULL;

	if (!sift_proj_preds_pass(filters, m->nfilter, row))
		return;
	switch (m->fn)
	{
		case SPM_COUNT_DISTINCT:
			break;
		case SPM_COUNT_STAR:
			st->cnt += sign;
			break;
		case SPM_COUNT:
			st->cnt += x->isnull ? 0 : sign;
			break;
		case SPM_SUM:
		case SPM_AVG:
			if (!x->isnull)
			{
				st->sum += sign * (int128) x->i;
				st->cnt += sign;
			}
			break;
		default:
			if (!x->isnull)
				take_extreme(st, cols->col[m->leaf].kind, m->fn == SPM_MIN, true, x->i, x->f);
			break;
	}
}

static void
key_of_row(const SiftProjSpec *s, const SiftProjColumns *cols, const SiftCell *row, SiftCell *key)
{
	for (int i = 0; i < s->nkeys; i++)
	{
		key[i] = row[s->key[i].leaf];
		if (s->key[i].fn == SPF_TRUNC && !key[i].isnull)
			key[i].i = sift_proj_trunc_cell((SiftProjTime) cols->col[s->key[i].leaf].time, key[i].i, (SiftProjUnit) s->key[i].unit);
	}
}

bool
sift_proj_cube_add(SiftProjCube *c, const SiftCell *row, int sign)
{
	SiftCell	key[SIFT_PROJ_MAX_COLS];
	SiftProjGroup *g;

	if (sign < 0 && !sift_proj_spec_invertible(&c->spec))
		return false;
	key_of_row(&c->spec, c->cols, row, key);
	g = group_for(c, key);
	c->settled = false;
	g->rows += sign;
	for (int m = 0; m < c->spec.nmeas; m++)
		measure_add(&g->st[m], &c->spec.meas[m], c->cols, c->filters[m], row, sign);
	return true;
}

static int
find_col(const SiftProjLayoutCol *layout, int n, int measure, SiftProjRole role)
{
	for (int i = 0; i < n; i++)
		if (layout[i].measure == measure && layout[i].role == role)
			return i;
	SIFT_INVARIANT(false, "the layout of a stored projection has role %d of measure %d", (int) role, measure);
	return -1;
}

static const StoredCols *
stored_cols_of(SiftProjCube *c, const SiftProjSpec *src, const SiftProjLayoutCol *layout, int n)
{
	StoredCols *sc = &c->stored_cols;
	StoredCols	tmp;

	if (sc->src == src && sc->layout == layout && sc->nlayout == n)
		return sc;
	tmp = (StoredCols) {src, layout, n, find_col(layout, n, -1, SPR_ROWS)};
	for (int m = 0; m < src->nmeas; m++)
		switch (src->meas[m].fn)
		{
			case SPM_COUNT_DISTINCT:
				break;
			case SPM_COUNT_STAR:
			case SPM_COUNT:
				tmp.at[m][0] = find_col(layout, n, m, SPR_COUNT);
				break;
			case SPM_SUM:
			case SPM_AVG:
				tmp.at[m][0] = find_col(layout, n, m, SPR_SUM_HI);
				tmp.at[m][1] = find_col(layout, n, m, SPR_SUM_LO);
				tmp.at[m][2] = find_col(layout, n, m, SPR_SUM_NN);
				break;
			default:
				tmp.at[m][0] = find_col(layout, n, m, src->meas[m].fn == SPM_MIN ? SPR_MIN : SPR_MAX);
				break;
		}
	*sc = tmp;
	return sc;
}

static SiftProjMState
state_of_stored(const SiftProjSpec *src, const int *at, int m, const SiftCell *stored)
{
	SiftProjMState st = {0};

	switch (src->meas[m].fn)
	{
		case SPM_COUNT_STAR:
		case SPM_COUNT:
			st.cnt = stored[at[0]].i;
			break;
		case SPM_SUM:
		case SPM_AVG:
			st.sum = sift_i128_from_parts(stored[at[0]].i, (uint64) stored[at[1]].i);
			st.cnt = stored[at[2]].i;
			break;
		default:
			st.has = !stored[at[0]].isnull;
			st.mi = stored[at[0]].i;
			st.mf = stored[at[0]].f;
			break;
	}
	return st;
}

static void
measure_merge(SiftProjMState *dst, const SiftProjMeasure *m, const SiftProjColumns *cols, const SiftProjMState *in)
{
	switch (m->fn)
	{
		case SPM_COUNT_DISTINCT:
			break;
		case SPM_COUNT_STAR:
		case SPM_COUNT:
			dst->cnt += in->cnt;
			break;
		case SPM_SUM:
		case SPM_AVG:
			dst->sum += in->sum;
			dst->cnt += in->cnt;
			break;
		default:
			take_extreme(dst, cols->col[m->leaf].kind, m->fn == SPM_MIN, in->has, in->mi, in->mf);
			break;
	}
}

/* A FILTER of the query that names group columns of the stored row only: tested on the stored key cells, laid out as the relation's columns */
static bool
stored_filter_passes(SiftProjCube *c, const SiftProjSpec *src, int measure, const SiftCell *stored)
{
	if (c->scratch == NULL)
		c->scratch = MemoryContextAllocZero(c->cx, Max(c->cols->n, 1) * sizeof(SiftCell));
	for (int i = 0; i < src->nkeys; i++)
		if (sift_proj_leaf_key(src, src->key[i].leaf) == i)
			c->scratch[src->key[i].leaf] = stored[i];
	return sift_proj_preds_pass(c->filters[measure], c->spec.meas[measure].nfilter, c->scratch);
}

void
sift_proj_cube_absorb(SiftProjCube *c, const SiftProjSpec *src, const SiftProjLayoutCol *layout, int nlayout, const SiftProjRollup *map, const SiftCell *stored)
{
	SiftCell	key[SIFT_PROJ_MAX_COLS];
	SiftProjGroup *g;
	const StoredCols *sc = stored_cols_of(c, src, layout, nlayout);
	int64		rows = stored[sc->rows].i;

	for (int i = 0; i < c->spec.nkeys; i++)
	{
		SIFT_INVARIANT(map->src_key[i] >= 0 && map->src_key[i] < nlayout, "a stored key column within the layout");
		key[i] = stored[map->src_key[i]];
		if (map->unit[i] != SPU_NONE && !key[i].isnull)
			key[i].i = sift_proj_trunc_cell((SiftProjTime) c->cols->col[c->spec.key[i].leaf].time, key[i].i, (SiftProjUnit) map->unit[i]);
	}
	g = group_for(c, key);
	c->settled = false;
	g->rows += rows;
	for (int j = 0; j < c->spec.nmeas; j++)
	{
		SiftProjMState in;

		if (map->filter_mode[j] == SPFM_ON_KEY && !stored_filter_passes(c, src, j, stored))
			continue;
		in = map->src_meas[j] < 0 ? (SiftProjMState) {.cnt = rows} : state_of_stored(src, sc->at[map->src_meas[j]], map->src_meas[j], stored);
		measure_merge(&g->st[j], &c->spec.meas[j], c->cols, &in);
	}
}

uint64
sift_proj_cube_size(const SiftProjCube *c)
{
	return c->ngroups;
}

SiftProjGroup *
sift_proj_cube_touch(SiftProjCube *c, const SiftCell *key)
{
	c->settled = false;
	return group_for(c, key);
}

/* Drops the groups whose rows were all taken away */
static void
settle(SiftProjCube *c)
{
	uint64		n = 0;

	if (c->settled)
		return;
	c->settled = true;
	for (uint64 i = 0; i < c->ngroups; i++)
	{
		if (c->g[i]->rows == 0)
		{
			pfree(c->g[i]);
			continue;
		}
		c->g[n] = c->g[i];
		c->hash[n++] = c->hash[i];
	}
	if (n != c->ngroups)
	{
		c->ngroups = n;
		if (c->tab != NULL)
			rehash(c, c->tabcap);
	}
}

uint64
sift_proj_cube_ngroups(SiftProjCube *c)
{
	settle(c);
	return c->ngroups;
}

const SiftProjGroup *
sift_proj_cube_group(SiftProjCube *c, uint64 i)
{
	settle(c);
	return c->g[i];
}

MemoryContext
sift_proj_cube_cx(const SiftProjCube *c)
{
	return c->cx;
}

void
sift_proj_cube_free(SiftProjCube *c)
{
	if (c != NULL)
		MemoryContextDelete(c->cx);
}

static int
group_cmp(const void *a, const void *b, void *arg)
{
	const SiftProjGroup *x = *(SiftProjGroup *const *) a,
			   *y = *(SiftProjGroup *const *) b;
	const SiftProjCube *c = arg;

	for (int i = 0; i < c->spec.nkeys; i++)
	{
		int			r = cell_cmp(key_kind(&c->spec, c->cols, i), &x->key[i], &y->key[i]);

		if (r != 0)
			return r;
	}
	return 0;
}

static SiftCell
int_cell(int64 v)
{
	return (SiftCell) {.i = v};
}

static void
stored_measure(const SiftProjMeasure *m, const SiftProjColumns *cols, const SiftProjMState *st, SiftCell **at)
{
	SiftCell   *o = *at;

	switch (m->fn)
	{
		case SPM_COUNT_DISTINCT:
			break;
		case SPM_COUNT_STAR:
		case SPM_COUNT:
			*o++ = int_cell(st->cnt);
			break;
		case SPM_SUM:
		case SPM_AVG:
			*o++ = int_cell((int64) (st->sum >> 64));
			*o++ = int_cell((int64) (uint64) st->sum);
			*o++ = int_cell(st->cnt);
			break;
		default:
			*o = (SiftCell) {.isnull = !st->has,.i = st->mi,.f = st->mf};
			o++;
			(void) cols;
			break;
	}
	*at = o;
}

bool
sift_proj_cube_rows(SiftProjCube *c, SiftProjRowsFn visit, void *arg)
{
	SiftProjLayoutCol layout[SIFT_PROJ_LAYOUT_MAX];
	int			nl = sift_proj_layout(&c->spec, c->cols, layout);
	int			batch;
	SiftProjGroup **sorted;
	SiftCell   *rows;
	bool		ok = true;

	settle(c);
	if (c->ngroups == 0)
		return true;
	batch = (int) Min(c->ngroups, (uint64) 64);
	/* check-memory: allow bounded by caller work_mem or maintenance_work_mem budget */
	sorted = memcpy(MemoryContextAllocHuge(CurrentMemoryContext, (Size) c->ngroups * sizeof(SiftProjGroup *)), c->g, (Size) c->ngroups * sizeof(SiftProjGroup *));
	qsort_arg(sorted, c->ngroups, sizeof(SiftProjGroup *), group_cmp, c);
	rows = palloc(batch * nl * sizeof(SiftCell));
	for (uint64 base = 0; ok && base < c->ngroups; base += batch)
	{
		int			n = (int) Min((uint64) batch, c->ngroups - base);

		for (int r = 0; r < n; r++)
		{
			const SiftProjGroup *g = sorted[base + r];
			SiftCell   *at = rows + r * nl;

			memcpy(at, g->key, c->spec.nkeys * sizeof(SiftCell));
			at += c->spec.nkeys;
			*at++ = int_cell(g->rows);
			for (int m = 0; m < c->spec.nmeas; m++)
				stored_measure(&c->spec.meas[m], c->cols, &g->st[m], &at);
		}
		ok = visit(arg, rows, base, n, nl);
	}
	pfree(rows);
	pfree(sorted);
	return ok;
}
