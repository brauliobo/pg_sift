/*
 * col/f2/scope/over.c - what the summary of a scope lacks, or counts too many, for a snapshot. The rows of the parts it does not name and of the slabs are added to the cube of each key their
 * member belongs to; the rows of the parts it names that the snapshot does not see (a deletion vector, a pending delete, an inserter that is not settled) are taken out of it. Both are rows read
 * once, each granule that holds some decoded once for every key, and kept with the keys their members belong to, so that a key's cube of them is a read of its own rows.
 * A row is seen by the rules of sift_part_count_visible: its inserter (the version vector, the slab batch), the deletion vector of its part and the pending deletes of its partition.
 */
/* check-memory: allow-allocs the rows kept are the overlay of one snapshot, which sift_f2s_overlay_open and gone_open bound */
#include "postgres.h"

#include "access/xact.h"

#include "core/page_io.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/scope/scope.h"
#include "col/f2/l0/slab.h"
#include "col/f2/part/vis.h"
#include "col/f2/tier/host.h"
#include "core/cmp.h"
#include "core/memtrack.h"

#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/store/jsonb_path.h"

struct GoneGranule
{
	SiftF2ScopeSlot *s;
	uint32		g;
	uint32		n;
	uint16	   *rows;
};

static SiftTidIndexEntry *
slot_tix(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	if (s->tix == NULL)
	{
		SiftPart   *part = sift_f2s_slot_part(p, s);
		uint64		len;
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		s->tix = sift_part_read_section(p->rel, part, SEC_TID_INDEX, &len);
		MemoryContextSwitchTo(old);
		if (s->tix == NULL || len != (uint64) part->hdr.ngranules * sizeof(SiftTidIndexEntry))
			SIFT_SEG_CORRUPT(p->rel, part->hdr.part_gen, "The part has no usable TID index.");
	}
	return s->tix;
}

uint32
sift_f2s_unseen_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, uint16 *rows, uint32 n)
{
	const SiftGranuleDesc *dir;
	SiftPart   *part;
	const FullTransactionId xmin = sift_vis_snap_xmin(p->snap);
	uint64	   *tids = NULL;
	SiftRowVer *vers = NULL;
	uint16	   *own,
			   *merged;
	uint32		nown = 0;

	if (!s->unseen)
		return n;
	(void) sift_f2s_slot_px(p, s);
	dir = sift_f2s_slot_gdir(p, s);
	part = sift_f2s_slot_part(p, s);
	if (s->px != NULL)
	{
		const SiftColDeltaGranMap *gm = sift_f2s_slot_gran_map(p, s, g);
		const bool	moved = sift_cdi_gran_remaps(gm);

		if (moved || sift_pdel_idx_may_hit_granule(s->px, &slot_tix(p, s)[g]))
		{
			tids = sift_part_read_tids(p->rel, part, dir, g);
			if (moved)
				sift_cdi_remap_tids(gm, tids, dir[g].nrows);
		}
	}
	if (!sift_vis_granule_inserts_settled(&s->d, &dir[g], xmin))
		vers = sift_part_read_vers(p->rel, part, dir, g);
	if (tids == NULL && vers == NULL)
		return n;
	own = palloc(Max(dir[g].nrows, 1) * sizeof(uint16));
	for (uint32 r = 0; r < dir[g].nrows; r++)
		if ((tids != NULL && sift_pdel_idx_has(s->px, tids[r])) || (vers != NULL && !sift_vis_inserted_cached(&p->xc, vers[r].xmin, vers[r].cmin)))
			own[nown++] = (uint16) r;
	merged = palloc(SIFT_GRANULE_ROWS * sizeof(uint16));
	n = sift_scope_excl_union(rows, n, own, nown, merged, SIFT_GRANULE_ROWS);
	memcpy(rows, merged, n * sizeof(uint16));
	pfree(own);
	pfree(merged);
	return n;
}

#define ROWSET_FIRST_CAP	256

/* MEM[MEM-SCOPE-06]: overlay rowset columns grown by doubling from 256 rows (was all rows) */
static void
rowset_room(struct SiftF2ScopeRowSet *a, uint32 extra)
{
	const SiftF2ScopeCfg *sc = a->sc;
	const uint32 cap = Max(a->n + extra, a->cap * 2);

	if (a->n + extra <= a->cap)
		return;
#define REGROW(col, T) ((col) = (col) ? repalloc((col), (Size) cap * sizeof(T)) : palloc((Size) cap * sizeof(T)))
	REGROW(a->member, int64);
	REGROW(a->src, uint32);
	REGROW(a->g, uint32);
	REGROW(a->row, uint32);
	if (sc->time_leaf >= 0)
	{
		REGROW(a->time, int64);
		REGROW(a->time_null, uint8);
	}
	for (int d = 0; d < sc->shape.ndims; d++)
		REGROW(a->dim[d], int64);
	for (int m = 0; m < sc->shape.nmeas; m++)
	{
		REGROW(a->meas[m], int64);
		REGROW(a->meas_null[m], uint8);
	}
#undef REGROW
	a->cap = cap;
}

static struct SiftF2ScopeRowSet *
rowset_new(SiftF2ScopeParts *p, bool owned_only)
{
	struct SiftF2ScopeRowSet *a = palloc0(sizeof(*a));

	a->only_keys = owned_only && p->nfkeys > 0 ? p : NULL;
	a->sc = p->sc;
	a->shape = p->sc->shape;
	rowset_room(a, ROWSET_FIRST_CAP);
	return a;
}

/* Row i of a decoded granule, after the rows of a (room for it made); a row of no member counts for no key and is left out */
static void
rowset_append(struct SiftF2ScopeRowSet *a, const SiftScopeRows *r, uint32 i, uint32 row)
{
	const uint32 k = a->n;

	if (r->member_null[i] || (a->only_keys != NULL && !sift_f2s_owns_any(a->only_keys, r->member[i], a->only_keys->fkeys, a->only_keys->nfkeys)))
		return;
	a->member[k] = r->member[i];
	a->src[k] = SIFT_F2S_SRC_PART | (uint32) a->cur_slot;
	a->g[k] = a->cur_g;
	a->row[k] = row;
	if (a->time != NULL)
	{
		a->time[k] = r->time[i];
		a->time_null[k] = r->time_null[i];
	}
	for (int d = 0; d < a->sc->shape.ndims; d++)
		a->dim[d][k] = r->dim[d][i];
	for (int m = 0; m < a->sc->shape.nmeas; m++)
	{
		a->meas[m][k] = r->meas[m][i];
		a->meas_null[m][k] = r->meas_null[m][i];
	}
	a->n++;
}

static void
added_slab(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, const SiftRowBuf *rb, const SiftPendDelIndex *px, uint32 buf)
{
	const SiftF2ScopeCfg *sc = a->sc;

	rowset_room(a, (uint32) rb->n);
	if (sc->mem != NULL)
		sift_f2s_mem_hold(sc->mem);
	for (int r = 0; r < rb->n; r++)
	{
		const uint32 k = a->n;
		int64		member;

		if (!sift_vis_inserted_cached(&p->xc, rb->xmin[r], rb->cmin[r]) || (px != NULL && sift_pdel_idx_has(px, rb->tid[r])) ||
			(p->excl_leaf >= 0 && !rb->isnull[p->excl_leaf][r]) || !sift_f2s_mem_slab(sc, rb, r, &member) ||
			(a->only_keys != NULL && !sift_f2s_owns_any(p, member, p->fkeys, p->nfkeys)))
			continue;
		a->member[k] = member;
		a->src[k] = buf;
		a->g[k] = 0;
		a->row[k] = r;
		if (a->time != NULL)
		{
			a->time[k] = rb->i[sc->time_leaf][r] * sc->time_unit;
			a->time_null[k] = rb->isnull[sc->time_leaf][r];
		}
		for (int d = 0; d < sc->shape.ndims; d++)
			a->dim[d][k] = rb->isnull[sc->dim_leaf[d]][r] ? -1 : rb->i[sc->dim_leaf[d]][r];
		for (int m = 0; m < sc->shape.nmeas; m++)
		{
			const int	leaf = sc->meas_leaf[m];

			if (m >= sift_f2s_base_measures(sc))
			{
				sift_f2s_map_slab(p, rb, r, m, &a->meas[m][k], &a->meas_null[m][k]);
				continue;
			}
			if (sc->shape.float_meas >> m & 1)
				memcpy(&a->meas[m][k], &rb->f[leaf][r], sizeof(double));
			else
				a->meas[m][k] = rb->i[leaf][r];
			a->meas_null[m][k] = rb->isnull[leaf][r];
		}
		a->n++;
	}
	if (sc->mem != NULL)
		sift_f2s_mem_release(sc->mem);
}

static void rowset_index(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a);

static int
by_member(const void *a, const void *b, void *arg)
{
	const int64 *m = arg;
	const uint32 x = *(const uint32 *) a,
				y = *(const uint32 *) b;

	return m[x] < m[y] ? -1 : m[x] > m[y] ? 1 : x < y ? -1 : x > y;
}

typedef struct RowCol
{
	void	  **base;
	Size		width;
} RowCol;

/* Row i takes what row perm[i] held, in every column, by following the cycles of perm: a bit for each row and one value for each column, no second copy of the columns */
static void
columns_permute(RowCol *cols, int ncols, const uint32 *perm, uint32 n)
{
	uint8	   *seen = palloc0(n / 8 + 1);
	char	   *hold = palloc(ncols * sizeof(int64));

	for (uint32 i = 0; i < n; i++)
	{
		uint32		j = i;

		if (seen[i / 8] >> (i % 8) & 1)
			continue;
		for (int c = 0; c < ncols; c++)
			memcpy(hold + c * sizeof(int64), (char *) *cols[c].base + (Size) i * cols[c].width, cols[c].width);
		for (;;)
		{
			const uint32 k = perm[j];

			seen[j / 8] |= 1 << (j % 8);
			for (int c = 0; c < ncols; c++)
				memcpy((char *) *cols[c].base + (Size) j * cols[c].width, k == i ? hold + c * sizeof(int64) : (char *) *cols[c].base + (Size) k * cols[c].width, cols[c].width);
			if (k == i)
				break;
			j = k;
		}
	}
	pfree(seen);
	pfree(hold);
}

/* Orders the rows by member and tells the runs: a key's cube is the rows of the runs of the members it owns, whatever the pairs are by then */
static void
rowset_finish(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a)
{
	const uint32 n = a->n;
	uint32	   *perm = palloc(Max(n, 1) * sizeof(uint32));
	RowCol		cols[4 + 2 + SIFT_SCOPE_DIMS_CAP + 2 * SIFT_SCOPE_MEAS_CAP] = {{(void **) &a->member, sizeof(int64)}, {(void **) &a->src, sizeof(uint32)}, {(void **) &a->g, sizeof(uint32)},
	{(void **) &a->row, sizeof(uint32)}};
	int			ncols = 4;

	for (uint32 i = 0; i < n; i++)
		perm[i] = i;
	qsort_arg(perm, n, sizeof(uint32), by_member, a->member);
	if (a->time != NULL)
	{
		cols[ncols++] = (RowCol) {(void **) &a->time, sizeof(int64)};
		cols[ncols++] = (RowCol) {(void **) &a->time_null, sizeof(uint8)};
	}
	for (int d = 0; d < a->sc->shape.ndims; d++)
		cols[ncols++] = (RowCol) {(void **) &a->dim[d], sizeof(int64)};
	for (int m = 0; m < a->sc->shape.nmeas; m++)
	{
		cols[ncols++] = (RowCol) {(void **) &a->meas[m], sizeof(int64)};
		cols[ncols++] = (RowCol) {(void **) &a->meas_null[m], sizeof(uint8)};
	}
	/* MEM[MEM-SCOPE-06]: rowset_finish permutes columns in place, shrinks to n (was 2nd copy: 2.5x) */
	columns_permute(cols, ncols, perm, n);
	for (int c = 0; c < ncols; c++)
		*cols[c].base = repalloc(*cols[c].base, Max(n, 1) * cols[c].width);
	a->cap = n;
	a->run_first = palloc((n + 1) * sizeof(uint32));
	for (uint32 i = 0; i < n; i++)
		if (i == 0 || a->member[i] != a->member[i - 1])
			a->run_first[a->nruns++] = i;
	a->run_first[a->nruns] = n;
	pfree(perm);
	a->rows = (SiftScopeRows) {.n = n,.member = a->member,.time = a->time,.time_null = a->time_null};
	for (int d = 0; d < a->sc->shape.ndims; d++)
		a->rows.dim[d] = a->dim[d];
	for (int m = 0; m < a->sc->shape.nmeas; m++)
	{
		a->rows.meas[m] = a->meas[m];
		a->rows.meas_null[m] = a->meas_null[m];
	}
	rowset_index(p, a);
	a->sc = NULL;
}

/* The runs of the members each key holds, by key, so a key can read its rows directly */
static void
rowset_index(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a)
{
	SiftScopePairMap *pm;
	uint32	   *fill;

	if (a->nruns == 0)
		return;
	pm = sift_f2s_pairs(p);
	if (pm->base != NULL)
		pm = p->pm_object;
	fill = palloc0((pm->nkeys + 1) * sizeof(uint32));

	a->nkeys = pm->nkeys;
	a->key_val = memcpy(palloc(Max(pm->nkeys, 1) * sizeof(int64)), pm->scope_keys, pm->nkeys * sizeof(int64));
	a->key_off = palloc0((pm->nkeys + 1) * sizeof(uint32));
	for (int pass = 0; pass < 2; pass++)
	{
		for (uint32 j = 0; j < a->nruns; j++)
		{
			uint64		lo,
						hi;

			if (!sift_spm_find(pm, a->member[a->run_first[j]], &lo, &hi))
				continue;
			for (uint64 q = lo; q < hi; q++)
			{
				const uint32 ord = pm->key_ordinals[q];

				if (pass == 0)
					a->key_off[ord + 1]++;
				else
					a->key_run[a->key_off[ord] + fill[ord]++] = j;
			}
		}
		if (pass == 0)
		{
			for (uint32 k = 0; k < pm->nkeys; k++)
				a->key_off[k + 1] += a->key_off[k];
			a->key_run = palloc(Max(a->key_off[pm->nkeys], 1) * sizeof(uint32));
		}
	}
	pfree(fill);
}

static const int64 *
find_i64(const int64 *v, uint32 n, int64 x)
{
	return n > 0 ? bsearch(&x, v, n, sizeof(int64), sift_cmp_i64) : NULL;
}

/* The run of the member, UINT32_MAX when the set has none */
static uint32
run_of(const struct SiftF2ScopeRowSet *a, int64 member)
{
	uint32		lo = 0,
				hi = a->nruns;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (a->member[a->run_first[mid]] < member)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < a->nruns && a->member[a->run_first[lo]] == member ? lo : UINT32_MAX;
}

/* The runs of the members the key owns under the pairs of the read: those the object's pairs give it, but for the members the pairs of the read changed, and those of them it holds now */
uint32 *
sift_f2s_key_runs(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 key, uint32 *n)
{
	const int64 *at = find_i64(a->key_val, a->nkeys, key);
	const uint32 ord = at != NULL ? (uint32) (at - a->key_val) : 0;
	const uint32 first = at != NULL ? a->key_off[ord] : 0,
				last = at != NULL ? a->key_off[ord + 1] : 0;
	uint32	   *runs = palloc(Max(last - first + p->npair_changed, 1) * sizeof(uint32));

	*n = 0;
	for (uint32 i = first; i < last; i++)
		if (find_i64(p->pair_changed, p->npair_changed, a->member[a->run_first[a->key_run[i]]]) == NULL)
			runs[(*n)++] = a->key_run[i];
	for (uint32 c = 0; c < p->npair_changed; c++)
	{
		const uint32 j = run_of(a, p->pair_changed[c]);

		if (j != UINT32_MAX && sift_f2s_owns(p, p->pair_changed[c], key))
			runs[(*n)++] = j;
	}
	return runs;
}

static bool
rowset_cube(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 scope_key, SiftScopeSpan span, SiftScopeCubeAcc *out)
{
	uint32		nruns;
	uint32	   *runs = sift_f2s_key_runs(p, a, scope_key, &nruns);

	sift_scube_init(out, a->shape);
	for (uint32 r = 0; r < nruns; r++)
		for (uint32 i = a->run_first[runs[r]]; i < a->run_first[runs[r] + 1]; i++)
			if (span.all || (a->time != NULL && sift_scope_span_has(&span, a->time[i], a->time_null[i])))
				sift_scube_add_row(out, &a->rows, i, NULL);
	pfree(runs);
	if (out->row_count > 0)
		return true;
	sift_scube_free(out);
	return false;
}

bool
sift_f2s_added_cube(void *arg, int64 scope_key, SiftScopeSpan span, SiftScopeCubeAcc *out)
{
	SiftF2ScopeParts *p = arg;

	return rowset_cube(p, p->added, scope_key, span, out);
}

uint32
sift_f2s_added_months(void *arg, int64 scope_key, const int32 **months)
{
	SiftF2ScopeParts *p = arg;
	struct SiftF2ScopeRowSet *a = p->added;
	uint32		nruns,
				n = 0,
				nrows = 0;
	uint32	   *runs = sift_f2s_key_runs(p, a, scope_key, &nruns);
	int32	   *all;

	for (uint32 r = 0; r < nruns; r++)
		nrows += a->run_first[runs[r] + 1] - a->run_first[runs[r]];
	/* MEM[MEM-SCOPE-06]: added_months 4 B per row of the key (was 4 B per row of the whole overlay) */
	all = palloc(Max(nrows, 1) * sizeof(int32));

	for (uint32 r = 0; a->time != NULL && r < nruns; r++)
		for (uint32 i = a->run_first[runs[r]]; i < a->run_first[runs[r] + 1]; i++)
			if (!a->time_null[i])
				all[n++] = sift_scope_month_of(a->time[i]);
	pfree(runs);
	qsort(all, n, sizeof(int32), sift_cmp_i32);
	*months = all;
	return n;
}

/* The rows of the overlay a read is worth: a tenth of those of the parts the summary names, within bounds */
static uint64
overlay_cap(const SiftF2ScopeParts *p)
{
	uint64		object_rows = 0;

	for (int i = 0; i < p->n; i++)
		object_rows += p->s[i].d.nrows;
	return Min(Max(object_rows / 100 * SIFT_SCOPE_OVERLAY_PCT, SIFT_SCOPE_OVERLAY_MIN_ROWS), SIFT_SCOPE_OVERLAY_MAX_ROWS);
}

/* The pending deletes of each partition of the manifest the snapshot sees, built when first asked for */
const SiftPendDelIndex *
sift_f2s_slot_px(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	if (!s->px_lazy)
		return s->px;
	for (int k = 0; k < p->mr.n; k++)
	{
		if (p->mr.entries[k].part_id != s->part_id)
			continue;
		if (!p->px_built[k])
		{
			int			ndead = 0;
			uint64	   *dead = sift_f2_pending_dead(p->rel, &p->mr.entries[k], p->snap, &ndead);
			MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

			p->px_part[k] = ndead > 0 ? sift_pdel_idx_build(dead, ndead) : NULL;
			p->px_built[k] = true;
			MemoryContextSwitchTo(old);
			/* MEM[MEM-SCOPE-07]: pending_dead array freed after pdel_idx_build (8 B per pending delete) */
			if (dead != NULL)
				pfree(dead);
		}
		s->px = p->px_part[k];
	}
	s->px_lazy = false;
	return s->px;
}

/* The partitions of the manifest the snapshot sees: the pending deletes of each (set on its parts); false when the rows of the parts and of the slabs are more than a read is worth. The slabs are read one partition at a time (added_open) */
static bool
load_partitions(SiftF2ScopeParts *p, const SiftManifestRead *mr, uint64 max_rows, uint64 *rows)
{
	const FullTransactionId xmin = sift_vis_snap_xmin(p->snap);
	uint64		npend = 0;
	SiftGenMap	part_at;

	*rows = 0;
	sift_f2s_gen_map_init(&part_at, (uint32) mr->n);
	for (int k = 0; k < mr->n; k++)
	{
		const SiftPartitionEntry *e = &mr->entries[k];
		int			ndead = 0;
		uint64	   *dead = sift_f2_pending_dead(p->rel, e, p->snap, &ndead);

		npend += ndead;
		p->px_part[k] = ndead > 0 ? sift_pdel_idx_build(dead, ndead) : NULL;
		p->px_built[k] = true;
		/* MEM[MEM-SCOPE-07]: partition slabs stream one at a time in added_open (was all mr->n resident) */
		if (dead != NULL)
			pfree(dead);
		sift_f2s_gen_map_put(&part_at, e->part_id + 1, (uint32) k);
		if (npend > SIFT_SCOPE_OVERLAY_PEND_MAX)
			return false;
	}
	for (int i = 0; i < p->n + p->nadd; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		const bool	settled = sift_vis_part_inserts_settled(&s->d, xmin);
		uint32		k;

		if (!sift_f2s_gen_map_find(&part_at, s->part_id + 1, &k))
			continue;
		s->px = p->px_part[k];
		s->unseen = p->px_part[k] != NULL || !settled;
		*rows += i >= p->n || !settled ? s->d.nrows : 0;
	}
	return *rows <= max_rows;
}

/* The slots of the partitions that have pending deletes may hold rows the snapshot does not see; which of them is left to the first read of their rows (sift_f2s_slot_px) */
static void
slots_unseen_lazy(SiftF2ScopeParts *p, const SiftManifestRead *mr)
{
	const FullTransactionId xmin = sift_vis_snap_xmin(p->snap);

	for (int k = 0; k < mr->n; k++)
		for (int i = 0; i < p->n + p->nadd; i++)
		{
			SiftF2ScopeSlot *s = &p->s[i];

			if (s->part_id != mr->entries[k].part_id)
				continue;
			s->px_lazy = mr->entries[k].pend_del_blk != InvalidBlockNumber;
			s->unseen = s->px_lazy || !sift_vis_part_inserts_settled(&s->d, xmin);
		}
}

static void
parts_visibility_begin(SiftF2ScopeParts *p, const SiftManifestRead *mr)
{
	p->mr = *mr;
	p->px_part = palloc0(Max(mr->n, 1) * sizeof(SiftPendDelIndex *));
	p->px_built = palloc0(Max(mr->n, 1));
	sift_xid_cache_init(&p->xc, p->snap);
}

void
sift_f2s_stored_visibility(SiftF2ScopeParts *p, const SiftManifestRead *mr)
{
	parts_visibility_begin(p, mr);
	slots_unseen_lazy(p, mr);
}

/* The parts of the manifest the summary does not name, after the ones it does */
static void
add_unnamed_parts(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m)
{
	SiftGenMap	named;

	sift_f2s_meta_map(m, &named);
	for (int k = 0; k < plan->npartitions; k++)
	{
		const int	np = plan->partlists[k].nparts;
		const SiftPartDesc *parts = plan->partlists[k].parts;

		for (int j = 0; j < np; j++)
		{
			SiftPart   *part = NULL;
			uint32		at;
			uint32		ng = parts[j].ngranules;

			if (sift_f2s_gen_map_find(&named, parts[j].part_gen, &at))
				continue;
			if (ng == 0)
			{
				part = sift_part_open_desc(p->rel, &parts[j], (uint32) plan->partitions[k].part_id);
				ng = part->hdr.ngranules;
				if (ng == 0)
					continue;
			}
			if (p->n + p->nadd == p->cap)
				p->s = repalloc(p->s, (p->cap = Max(p->cap * 2, 16)) * sizeof(SiftF2ScopeSlot));
			p->s[p->n + p->nadd++] = (SiftF2ScopeSlot) {.part_gen = parts[j].part_gen,.part_id = plan->partitions[k].part_id,.d = parts[j],.ng = ng,.part = part};
		}
	}
}

static bool slot_paths_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s);

static bool
added_part_granule(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, bool *checked)
{
	SiftScopeRows r = {0};
	uint16		rows[SIFT_GRANULE_ROWS];
	uint32		n = 0;
	MemoryContext old;

	MemoryContextReset(p->gcx);
	old = MemoryContextSwitchTo(p->gcx);
	sift_f2s_decode_cols(p, s, g, NULL, 0, SIFT_F2S_NEED_MEMBER, &r);
	for (uint32 i = 0; i < r.n; i++)
		if (!r.member_null[i] && (a->only_keys == NULL || sift_f2s_owns_any(p, r.member[i], p->fkeys, p->nfkeys)))
		{
			Assert(n < lengthof(rows));
			rows[n++] = i;
		}
	MemoryContextSwitchTo(old);
	if (n == 0)
		return true;
	if (!*checked && !slot_paths_exact(p, s))
		return false;
	*checked = true;

	const uint16 *gone;
	uint32		ngone = sift_f2s_granule_excl(p, s, g, &gone);
	uint32		kept = 0;

	for (uint32 i = 0; i < n; i++)
		if (!sift_f2s_has_row(gone, ngone, rows[i]))
		{
			Assert(kept < lengthof(rows));
			rows[kept++] = rows[i];
		}
	if (kept != 0)
	{
		SiftScopeRows selected = {0};
		int64	   *members = MemoryContextAlloc(p->gcx, kept * sizeof(*members));

		for (uint32 i = 0; i < kept; i++)
			members[i] = r.member[rows[i]];
		MemoryContextSwitchTo(p->gcx);
		sift_f2s_decode_cols(p, s, g, rows, kept, SIFT_F2S_NEED_ALL & ~SIFT_F2S_NEED_MEMBER, &selected);
		selected.member = members;
		selected.member_null = palloc0(kept);
		MemoryContextSwitchTo(old);
		rowset_room(a, kept);
		for (uint32 i = 0; i < kept; i++)
			rowset_append(a, &selected, i, rows[i]);
	}
	return true;
}

static void
prime_slots(SiftF2ScopeParts *p, int first, int end, const SiftScopeReadMask *mask, bool gone)
{
	const SiftPartDesc *parts[SIFT_TIER_FETCH_BATCH];
	int			n = 0;

	for (int i = first; i < end; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];

		if (s->part != NULL || !(s->d.ext_flags & SIFT_PART_EXT_REMOTE) ||
			(gone && !s->dirty && p->excl_leaf < 0) || (mask != NULL && i < p->n && !sift_rmask_want_span(mask, s->base, s->ng)))
			continue;
		Assert(n < lengthof(parts));
		parts[n++] = &s->d;
	}
	if (n > 1)
		sift_tier_host_prime(p->rel, parts, n);
}

static bool
added_parts_rows(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p)
{
	for (int i = p->n; i < p->n + p->nadd; i++)
	{
		bool		checked = false;

		if ((i - p->n) % SIFT_TIER_FETCH_BATCH == 0)
			prime_slots(p, i, Min(p->n + p->nadd, i + SIFT_TIER_FETCH_BATCH), NULL, false);
		for (uint32 g = 0; g < p->s[i].ng; g++)
		{
			a->cur_slot = i;
			a->cur_g = g;
			if (!added_part_granule(a, p, &p->s[i], g, &checked))
				return false;
		}
	}
	return true;
}

static bool
slab_paths_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb)
{
	for (int m = 0; p->path_meas >> m; m++)
		if ((p->path_meas >> m) & 1)
			for (int r = 0; r < rb->n; r++)
				if (!sift_f2_path_tag_exact(rb->tag[p->sc->meas_leaf[m]][r]))
					return false;
	return true;
}

/* The slab of a partition, its rows added to the set; the buffer stays with the set when a row of it did (a row names it), else goes at once. False when the rows of parts and slabs pass max_rows */
static bool
added_slab_of(struct SiftF2ScopeRowSet **a, SiftF2ScopeParts *p, const SiftPartitionEntry *e, const SiftPendDelIndex *px, MemoryContext cx, uint64 *rows, uint64 max_rows)
{
/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(&p->store->spec);
	BlockNumber *pages;
	int			npages;
	uint32		before;

	sift_l0_slab_read(p->rel, e->part_id, e->l0_slab_blk, rb, &p->store->spec, p->snap, &pages, &npages);
	*rows += rb->n;
	if (*rows > max_rows || !slab_paths_exact(p, rb) || !sift_f2s_maps_slab_exact(p, rb))
	{
		sift_rowbuf_free(rb);
		return false;
	}
	if (rb->n == 0)
	{
		sift_rowbuf_free(rb);
		return true;
	}
	if (*a == NULL)
		*a = rowset_new(p, true);
	if ((*a)->bufs == NULL)
		(*a)->bufs = palloc(Max(p->mr.n, 1) * sizeof(SiftRowBuf *));
	before = (*a)->n;
	added_slab(*a, p, rb, px, (*a)->nbufs);
	if ((*a)->n == before)
	{
		sift_rowbuf_free(rb);
		return true;
	}
	MemoryContextSetParent(rb->cx, cx);
	(*a)->bufs[(*a)->nbufs++] = rb;
	return true;
}

static struct SiftF2ScopeRowSet *
added_open(SiftF2ScopeParts *p, const SiftManifestRead *mr, MemoryContext cx, uint64 rows, uint64 max_rows, bool *ok)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	struct SiftF2ScopeRowSet *a = NULL;

	*ok = true;
	for (int i = p->n; i < p->n + p->nadd; i++)
		rows += p->s[i].d.nrows;
	if (rows > 0)
	{
		a = rowset_new(p, true);
		*ok = added_parts_rows(a, p);
	}
	for (int k = 0; *ok && k < mr->n; k++)
		if (mr->entries[k].l0_slab_blk != InvalidBlockNumber)
			*ok = added_slab_of(&a, p, &mr->entries[k], p->px_part[k], cx, &rows, max_rows);
	if (*ok && a != NULL)
		rowset_finish(p, a);
	MemoryContextSwitchTo(old);
	return *ok ? a : NULL;
}

static bool
part_path_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf)
{
	const int	phys = sift_f2s_slot_phys(p, s, leaf);
	uint32		nexc;
	const SiftVariantExcSummary *exc;

	if (phys < 0 || (s->map != NULL && s->map->mode[leaf] != SIFT_CMAP_DIRECT))
		return false;
	exc = sift_f2s_slot_exc(p, s, &nexc);
	for (uint32 e = 0; e < nexc; e++)
		if (exc[e].col == phys && !sift_f2_path_granule_exact(p->rel, sift_f2s_slot_part(p, s), sift_f2s_slot_gdir(p, s), &exc[e]))
			return false;
	return true;
}

static bool
slot_paths_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;

	if (p->excl_leaf >= 0 && sift_f2s_is_table(p->store))
	{
		int			phys = sift_f2s_slot_phys(p, s, p->excl_leaf);
		uint32		nexc;
		const SiftVariantExcSummary *ex = sift_f2s_slot_exc(p, s, &nexc);

		if (phys < 0 || (s->map != NULL && s->map->mode[p->excl_leaf] != SIFT_CMAP_DIRECT))
			return false;
		for (uint32 e = 0; e < nexc; e++)
			if (ex[e].col == phys)
				return false;
	}
	for (int j = 0; p->map_meas != 0 && j < maps->n; j++)
		if (p->map_meas >> maps->entry[j].slot & 1 && !sift_f2s_map_part_exact(p, s, &maps->entry[j]))
			return false;
	for (int j = 0; p->path_meas >> j; j++)
		if ((p->path_meas >> j) & 1 && !part_path_exact(p, s, p->sc->meas_leaf[j]))
			return false;
	return true;
}

static bool
part_paths_exact(SiftF2ScopeParts *p, const SiftScopeMeta *m)
{
	SiftScopeReadMask mask = {0};
	const SiftScopeSpan all = {.all = true};
	bool		exact = true;

	if (p->path_meas == 0 && p->map_meas == 0 && (p->excl_leaf < 0 || !sift_f2s_is_table(p->store)))
		return true;
	if (p->nfkeys != 0)
		sift_f2s_read_mask(p, m, p->fkeys, p->nfkeys, p->changed, p->nchanged, &all, &mask);
	for (int i = 0; exact && i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];

		if (i % SIFT_TIER_FETCH_BATCH == 0)
			prime_slots(p, i, Min(p->n, i + SIFT_TIER_FETCH_BATCH), &mask, false);
		if (s->part_gen != 0 && sift_rmask_want_span(&mask, s->base, s->ng))
			exact = slot_paths_exact(p, s);
	}
	if (mask.want != NULL)
		pfree(mask.want);
	return exact;
}

bool
sift_f2s_overlay_open(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m)
{
	const SiftManifestRead mr = {.entries = plan->partitions,.n = plan->npartitions,.version = plan->manifest_version};
	uint64		rows;
	const uint64 cap = overlay_cap(p);
	bool		ok = true;

	parts_visibility_begin(p, &mr);
	add_unnamed_parts(p, plan, m);
	if (!load_partitions(p, &mr, cap, &rows) || !part_paths_exact(p, m))
		return false;
	p->added = added_open(p, &mr, GetMemoryChunkContext(p), rows, cap, &ok);
	return ok;
}

/* The granules of the parts the summary names that hold rows the snapshot does not see, each with those rows; false when they are more than max */
static bool
gone_granules(SiftF2ScopeParts *p, struct GoneGranule **out, uint32 *ngran, uint64 max, uint32 *total)
{
	uint32		cap = 0;
	struct GoneGranule *gran = NULL;
	SiftScopeReadMask mask = {0};
	bool		ok = true;

	*total = 0;
	*ngran = 0;
	if (p->meta != NULL && (p->nfkeys > 0 || !p->gone_span.all))
		sift_f2s_read_mask(p, p->meta, p->fkeys, p->nfkeys, p->changed, p->nchanged, &p->gone_span, &mask);
	for (int i = 0; ok && i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];

		if (i % SIFT_TIER_FETCH_BATCH == 0)
			prime_slots(p, i, Min(p->n, i + SIFT_TIER_FETCH_BATCH), &mask, true);

		if (s->part_gen == 0 || !sift_rmask_want_span(&mask, s->base, s->ng) || !sift_f2s_slot_dirty(p, s))
			continue;
		for (uint32 g = 0; g < s->ng; g++)
		{
			const uint16 *rows;
			uint32		n;

			if (!sift_rmask_want(&mask, s->base + g))
				continue;
			n = sift_f2s_granule_excl(p, s, g, &rows);
			if (n == 0)
				continue;
			if (*total + n > max)
			{
				ok = false;
				break;
			}
			if (*ngran == cap)
			{
				cap = Max(cap * 2, 16);
				gran = gran == NULL ? palloc(cap * sizeof(struct GoneGranule)) : repalloc(gran, cap * sizeof(struct GoneGranule));
			}
			gran[(*ngran)++] = (struct GoneGranule) {s, g, n, memcpy(palloc(n * sizeof(uint16)), rows, n * sizeof(uint16))};
			*total += n;
		}
	}
	if (mask.want != NULL)
		pfree(mask.want);
	*out = gran;
	return ok;
}

/* The rows of every granule of gran, decoded once: which keys they count for is told by the pairs of each read */
static struct SiftF2ScopeRowSet *
gone_rows(SiftF2ScopeParts *p, const struct GoneGranule *gran, uint32 ngran, uint32 total)
{
	struct SiftF2ScopeRowSet *a = rowset_new(p, false);
	SiftPartReadPage *page = ngran > 0 ? palloc0(sizeof(*page)) : NULL;

	rowset_room(a, total);
	for (uint32 k = 0; k < ngran; k++)
	{
		SiftScopeRows r = {0};
		MemoryContext old;

		MemoryContextReset(p->gcx);
		old = MemoryContextSwitchTo(p->gcx);
		sift_f2s_slot_part(p, gran[k].s)->read_page = page;
		sift_f2s_decode_rows(p, gran[k].s, gran[k].g, gran[k].rows, gran[k].n, false, &r);
		MemoryContextSwitchTo(old);
		rowset_room(a, gran[k].n);
		for (uint32 i = 0; i < gran[k].n; i++)
			rowset_append(a, &r, i, gran[k].rows[i]);
	}
	rowset_finish(p, a);
	return a;
}

static void
gone_open(SiftF2ScopeParts *p)
{
	struct GoneGranule *gran = NULL;
	uint32		ngran,
				total;

	if (gone_granules(p, &gran, &ngran, overlay_cap(p), &total))
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		if (ngran > 0)
			p->gone = gone_rows(p, gran, ngran, total);
		MemoryContextSwitchTo(old);
	}
	else
		p->gone_many = true;
	for (uint32 i = 0; i < ngran; i++)
		pfree(gran[i].rows);
	if (gran != NULL)
		pfree(gran);
	p->gone_read = true;
}

bool
sift_f2_scope_prepare_exclusions(SiftF2Scope *sc, SiftScopeSpan span)
{
	SiftF2ScopeParts *p = sc->entity.arg;

	p->gone_span = span;
	if (p->excl_leaf < 0)
		return true;
	gone_open(p);
	return !p->gone_many;
}

SiftScopeGone
sift_f2s_gone_cube(void *arg, int64 scope_key, int32 month, SiftScopeCubeAcc *out)
{
	SiftF2ScopeParts *p = arg;
	const bool	cacheable = month == SIFT_SCOPE_NO_MONTH && p->pair_gen != 0 && p->nchanged == 0 && !sift_f2s_mem_transient(p->sc->mem) &&
		!p->snap->takenDuringRecovery && !TransactionIdIsValid(GetTopTransactionIdIfAny());
	SiftScopeGone cached;
	bool		have;

	if (cacheable && sift_f2s_gone_cache_get(p, scope_key, out, &cached))
		return cached;
	if (!p->gone_read)
		gone_open(p);
	if (p->gone_many)
		return p->excl_leaf >= 0 ? SIFT_GONE_ABORT : SIFT_GONE_MANY;
	have = p->gone != NULL && rowset_cube(p, p->gone, scope_key, sift_scope_span_month(month), out);
	if (cacheable)
		sift_f2s_gone_cache_put(p, scope_key, have ? out : NULL);
	return have ? SIFT_GONE_ROWS : SIFT_GONE_NONE;
}
