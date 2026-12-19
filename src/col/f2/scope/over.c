/*
 * col/f2/scope/over.c - what the summary of a scope lacks, or counts too many, for a snapshot. The rows of the parts it does not name and of the slabs are added to the cube of each key their
 * member belongs to; the rows of the parts it names that the snapshot does not see (a deletion vector, a pending delete, an inserter that is not settled) are taken out of it. Both are rows read
 * once, each granule that holds some decoded once for every key, and kept with the keys their members belong to, so that a key's cube of them is a read of its own rows.
 * A row is seen by the rules of sift_part_count_visible: its inserter (the version vector, the slab batch), the deletion vector of its part and the pending deletes of its partition.
 */
/* check-memory: allow-allocs the rows kept are the overlay of one snapshot, which sift_f2s_overlay_open and gone_open bound */
#include "postgres.h"
#include "core/bounds.h"

#include "access/xact.h"

#include "core/page_io.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/del/pend.h"
#include "col/f2/key_sig.h"
#include "col/f2/marks.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/scope.h"
#include "col/f2/l0/slab.h"
#include "col/f2/part/vis.h"
#include "col/f2/tier/host.h"
#include "core/cmp.h"
#include "core/memtrack.h"

#include "col/f2/scope/int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/store/jsonb_path.h"
#include "col/f2/cube/span.h"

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

/* The pending deletes of each partition of the manifest the snapshot sees, built when first asked for */
static const SiftPendDelIndex *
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
			uint64	   *dead = sift_f2_pending_dead_head(p->rel, s->part_id, p->tails[k].pd_head, p->snap, &ndead);
			MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

			p->px_part[k] = sift_pdel_idx_chain(dead, ndead, NULL);
			p->px_built[k] = true;
			MemoryContextSwitchTo(old);
			/* MEM[MEM-SCOPE-07]: pending_dead array freed after pdel_idx_build (8 B per pending delete) */
			if (dead != NULL)
				pfree(dead);
		}
		s->px = sift_f2s_slot_pending(p, s, p->px_part[k]);
	}
	s->px_lazy = false;
	return s->px;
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
		if (sift_cdi_gran_remaps(gm) || sift_f2s_px_may_hit(p, s, g, &slot_tix(p, s)[g]))
			tids = sift_cdi_read_tids(p->rel, part, dir, g, gm);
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
	n = sift_excl_union_u16(rows, n, own, nown, merged, SIFT_GRANULE_ROWS);
	memcpy(rows, merged, n * sizeof(uint16));
	pfree(own);
	pfree(merged);
	return n;
}

#define ROWSET_FIRST_CAP	256

/* MEM[MEM-SCOPE-06]: overlay rowset columns grown by doubling from 256 rows (was all rows) */
void
sift_f2s_rowset_room(struct SiftF2ScopeRowSet *a, uint32 extra)
{
	const SiftF2ScopeCfg *sc = a->sc;
	const uint32 cap = Max(a->n + extra, a->cap * 2);
	const uint32 mm = a->need.meas_mask | a->need.map_mask;
	if (a->n + extra <= a->cap)
		return;
#define REGROW(col, T) ((col) = (col) ? repalloc((col), (Size) cap * sizeof(T)) : palloc((Size) cap * sizeof(T)))
	REGROW(a->member, int64);
	REGROW(a->src, uint32);
	REGROW(a->g, uint32);
	REGROW(a->row, uint32);
	if (a->want_rings)
		REGROW(a->tid, uint64);
	if (sc->time_leaf >= 0)
	{
		REGROW(a->time, int64);
		REGROW(a->time_null, uint8);
	}
	if (a->want_rings)
		for (int q = 1; q < sc->nrings; q++)
		{
			REGROW(a->ring[q - 1], int64);
			REGROW(a->ring_null[q - 1], uint8);
		}
	for (int d = 0; d < sc->shape.ndims; d++)
		if (a->need.dim_mask >> d & 1)
			REGROW(a->dim[d], int64);
	for (int m = 0; m < sc->shape.nmeas; m++)
		if (mm >> m & 1)
		{
			REGROW(a->meas[m], int64);
			REGROW(a->meas_null[m], uint8);
		}
#undef REGROW
	a->cap = cap;
}

struct SiftF2ScopeRowSet *
sift_f2s_rowset_new(SiftF2ScopeParts *p, bool owned_only)
{
	struct SiftF2ScopeRowSet *a = palloc0(sizeof(*a));
	a->only_keys = owned_only && p->nfkeys > 0 ? p : NULL;
	a->want_rings = owned_only;
	a->sc = p->sc;
	a->shape = p->sc->shape;
	a->need = p->need;
	sift_f2s_rowset_room(a, ROWSET_FIRST_CAP);
	return a;
}

/* Row i of a decoded granule, after the rows of a (room for it made), its member known to count */
static void
rowset_put(struct SiftF2ScopeRowSet *a, const SiftScopeRows *r, uint32 i, uint32 row)
{
	const uint32 k = a->n;
	a->member[k] = r->member[i];
	a->src[k] = SIFT_F2S_SRC_PART | (uint32) a->cur_slot;
	a->g[k] = a->cur_g;
	a->row[k] = row;
	if (a->time != NULL)
	{
		a->time[k] = r->time[i];
		a->time_null[k] = r->time_null[i];
	}
	if (a->want_rings)
	{
		a->tid[k] = 0;
		for (int q = 1; q < a->sc->nrings; q++)
			if (a->ring[q - 1] != NULL && r->extra[q - 1] != NULL)
			{
				a->ring[q - 1][k] = r->extra[q - 1][i];
				a->ring_null[q - 1][k] = r->extra_null[q - 1][i];
			}
	}
	for (int d = 0; d < a->sc->shape.ndims; d++)
		if (a->dim[d] != NULL && r->dim[d] != NULL)
			a->dim[d][k] = r->dim[d][i];
	for (int m = 0; m < a->sc->shape.nmeas; m++)
		if (a->meas[m] != NULL && r->meas[m] != NULL)
		{
			a->meas[m][k] = r->meas[m][i];
			a->meas_null[m][k] = r->meas_null[m][i];
		}
	a->n++;
}

/* The same for a row whose member is not known to count: a row of no member counts for no key and is left out */
void
sift_f2s_rowset_append(struct SiftF2ScopeRowSet *a, const SiftScopeRows *r, uint32 i, uint32 row)
{
	if (!r->member_null[i] && (a->only_keys == NULL || sift_f2s_owns_any(a->only_keys, r->member[i], a->only_keys->fkeys, a->only_keys->nfkeys)))
		rowset_put(a, r, i, row);
}

static inline bool
slab_row_in_span(const SiftF2ScopeParts *p, const SiftRowBuf *rb, int r)
{
	const int	tl = p->sc->time_leaf;
	return p->added_span.all || tl < 0 ||
		(!rb->isnull[tl][r] && sift_scope_span_has(&p->added_span, sift_scope_scale_time(rb->i[tl][r], p->sc->time_unit), false));
}

void
sift_f2s_added_slab_rows(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, const SiftRowBuf *rb, const SiftPendDelIndex *px, uint32 buf)
{
	sift_f2s_added_rows(a, p, rb, px, buf, 0, NULL, rb->n);
}

void
sift_f2s_added_rows(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, const SiftRowBuf *rb,
					const SiftPendDelIndex *px, uint32 buf, uint32 g, const uint16 *rows, uint32 n)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, f2s_added_rows_visits, count));
	const SiftF2ScopeCfg *sc = a->sc;
	sift_f2s_rowset_room(a, n);
	if (sc->mem != NULL)
		sift_f2s_mem_hold(sc->mem);
	for (uint32 i = 0; i < n; i++)
	{
		const int	r = rows != NULL ? rows[i] : i;
		const uint32 k = a->n;
		int64		member;
		if (!slab_row_in_span(p, rb, r) ||
			(rows == NULL && !sift_vis_inserted_cached(&p->xc, rb->xmin[r], rb->cmin[r])) || (px != NULL && sift_pdel_idx_has(px, rb->tid[r])) ||
			(p->excl_leaf >= 0 && !rb->isnull[p->excl_leaf][r]) || !sift_f2s_mem_slab(sc, rb, r, &member) ||
			(a->only_keys != NULL && !sift_f2s_owns_any(p, member, p->fkeys, p->nfkeys)) ||
			!sift_f2s_predicate_slab(p, rb, r))
			continue;
		a->member[k] = member;
		a->src[k] = buf;
		a->g[k] = g;
		a->row[k] = r;
		if (a->tid != NULL)
			a->tid[k] = rb->tid[r];
		if (a->time != NULL)
		{
			a->time[k] = sift_scope_scale_time(rb->i[sc->time_leaf][r], sc->time_unit);
			a->time_null[k] = rb->isnull[sc->time_leaf][r];
		}
		if (a->want_rings)
			for (int q = 1; q < sc->nrings; q++)
				if (a->ring[q - 1] != NULL)
				{
					const int	rl = sc->ring_leaf[q - 1];
					a->ring[q - 1][k] = sift_scope_scale_time(rb->i[rl][r], sc->ring_unit[q - 1]);
					a->ring_null[q - 1][k] = rb->isnull[rl][r];
				}
		for (int d = 0; d < sc->shape.ndims; d++)
			if (a->dim[d] != NULL)
				a->dim[d][k] = sift_f2s_dim_slab(p, rb, r, d);
		for (int m = 0; m < sc->shape.nmeas; m++)
		{
			const int	leaf = sc->meas_leaf[m];
			if (a->meas[m] == NULL)
				continue;
			if (m >= sift_f2s_base_measures(sc))
			{
				if ((sc->list_slot_mask >> m) & 1)
					sift_f2s_list_slab(p, rb, r, m, &a->meas[m][k], &a->meas_null[m][k]);
				else
					sift_f2s_map_slab(p, rb, r, m, &a->meas[m][k], &a->meas_null[m][k]);
				continue;
			}
			if (sc->shape.float_meas >> m & 1)
				memcpy(&a->meas[m][k], &rb->f[leaf][r], sizeof(double));
			else
				a->meas[m][k] = rb->i[leaf][r];
			a->meas_null[m][k] = sift_f2s_slab_meas_null(rb, leaf, r);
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
void
sift_f2s_rowset_finish(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a)
{
	const uint32 n = a->n;
	uint32	   *perm = palloc(Max(n, 1) * sizeof(uint32));
	RowCol		cols[4 + 1 + 2 + 2 * (SIFT_SCOPE_TOPK_RINGS_CAP - 1) + SIFT_SCOPE_DIMS_CAP + 2 * SIFT_SCOPE_MEAS_CAP] = {{(void **) &a->member, sizeof(int64)}, {(void **) &a->src, sizeof(uint32)}, {(void **) &a->g, sizeof(uint32)},
	{(void **) &a->row, sizeof(uint32)}};
	int			ncols = 4;

	for (uint32 i = 0; i < n; i++)
		perm[i] = i;
	qsort_arg(perm, n, sizeof(uint32), by_member, a->member);
	if (a->tid != NULL)
		cols[ncols++] = (RowCol) {(void **) &a->tid, sizeof(uint64)};
	if (a->time != NULL)
	{
		cols[ncols++] = (RowCol) {(void **) &a->time, sizeof(int64)};
		cols[ncols++] = (RowCol) {(void **) &a->time_null, sizeof(uint8)};
	}
	for (int q = 1; q < a->sc->nrings; q++)
		if (a->ring[q - 1] != NULL)
		{
			cols[ncols++] = (RowCol) {(void **) &a->ring[q - 1], sizeof(int64)};
			cols[ncols++] = (RowCol) {(void **) &a->ring_null[q - 1], sizeof(uint8)};
		}
	for (int d = 0; d < a->sc->shape.ndims; d++)
		if (a->dim[d] != NULL)
			cols[ncols++] = (RowCol) {(void **) &a->dim[d], sizeof(int64)};
	for (int m = 0; m < a->sc->shape.nmeas; m++)
		if (a->meas[m] != NULL)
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
	a->rows = (SiftScopeRows) {.n = n,.member = a->member,.time = a->time,.time_null = a->time_null,
		.dset_filter_meas_p1 = a->sc->shape.ndsets >= 2 && a->sc->dset_filter_meas >= 0 && (((a->need.meas_mask | a->need.map_mask) >> a->sc->dset_filter_meas) & 1) ? (uint8) (a->sc->dset_filter_meas + 1) : 0};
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

typedef struct KeyRun
{
	int64		key;
	uint32		run;
} KeyRun;

static int
key_run_cmp(const void *a, const void *b)
{
	const KeyRun *x = a,
			   *y = b;

	if (x->key != y->key)
		return x->key < y->key ? -1 : 1;
	return x->run < y->run ? -1 : x->run > y->run;
}

/*
 * The runs of the members each key holds, by key, so a key can read its rows directly: the keys the runs touch only, so the index grows with the overlay, not with the pairs. Keys are
 * taken by value as each member is looked up: a map read from the pair checkpoint numbers the keys of one member at a time.
 */
static void
rowset_index(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a)
{
	SiftScopePairMap *pm;
	KeyRun	   *kr;
	size_t		n = 0;

	if (a->nruns == 0)
		return;
	pm = sift_f2s_pairs(p);
	if (pm->base != NULL)
		pm = p->pm_object;
	for (uint32 j = 0; j < a->nruns; j++)
	{
		SiftScopeOwners it = sift_spm_owners(pm, a->member[a->run_first[j]]);

		n += it.end - it.pos;
	}
	kr = sift_f2s_pairs_array(n, sizeof(KeyRun));
	n = 0;
	for (uint32 j = 0; j < a->nruns; j++)
	{
		SiftScopeOwners it = sift_spm_owners(pm, a->member[a->run_first[j]]);
		uint32		ord;

		while (sift_spm_next(&it, &ord))
			kr[n++] = (KeyRun) {sift_spm_key_of(pm, ord), j};
	}
	qsort(kr, n, sizeof(KeyRun), key_run_cmp);
	a->nkeys = 0;
	for (size_t i = 0; i < n; i++)
		a->nkeys += i == 0 || kr[i].key != kr[i - 1].key;
	a->key_val = palloc(Max(a->nkeys, 1) * sizeof(int64));
	a->key_off = palloc((a->nkeys + 1) * sizeof(uint32));
	a->key_run = sift_f2s_pairs_array(n, sizeof(uint32));
	for (size_t i = 0, k = 0; i < n; i++)
	{
		if (i == 0 || kr[i].key != kr[i - 1].key)
		{
			a->key_val[k] = kr[i].key;
			a->key_off[k++] = (uint32) i;
		}
		a->key_run[i] = kr[i].run;
	}
	a->key_off[a->nkeys] = (uint32) n;
	pfree(kr);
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

void
sift_f2s_rowset_member_sink(const struct SiftF2ScopeRowSet *a, int64 member, SiftScopeSpan span, SiftF2sSink *k)
{
	const uint32 run = a != NULL ? run_of(a, member) : UINT32_MAX;

	if (run != UINT32_MAX)
		sift_f2s_rowset_run_sink(a, run, span, k);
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
	uint32		c = 0;

	*n = 0;
	for (uint32 i = first; i < last; i++)
	{
		const int64 member = a->member[a->run_first[a->key_run[i]]];

		while (c < p->npair_changed && p->pair_changed[c] < member)
			c++;
		if (c == p->npair_changed || p->pair_changed[c] != member)
			runs[(*n)++] = a->key_run[i];
	}
	for (uint32 i = 0; i < p->npair_changed; i++)
	{
		const uint32 j = run_of(a, p->pair_changed[i]);

		if (j != UINT32_MAX && sift_f2s_owns(p, p->pair_changed[i], key))
			runs[(*n)++] = j;
	}
	return runs;
}

bool
sift_f2s_added_cube(void *arg, int64 scope_key, SiftScopeSpan span, SiftScopeCubeAcc *out)
{
	SiftF2ScopeParts *p = arg;
	SiftF2sSink k = sift_f2s_sink_one(out, p->sc);

	sift_f2s_rowset_sink(p, p->added, scope_key, span, &k);
	if (out->row_count > 0)
		return true;
	sift_scube_free(out);
	return false;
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

/* The rows of the overlay a read is worth over a summary of object_rows: a tenth of them, within bounds */
uint64
sift_f2s_overlay_rows(uint64 object_rows)
{
	return Min(Max(object_rows / 100 * SIFT_SCOPE_OVERLAY_PCT, SIFT_SCOPE_OVERLAY_MIN_ROWS), SIFT_SCOPE_OVERLAY_MAX_ROWS);
}

/* The same for the parts the summary names */
uint64
sift_f2s_overlay_cap(const SiftF2ScopeParts *p)
{
	uint64		object_rows = 0;

	for (int i = 0; i < p->n; i++)
		object_rows += p->s[i].d.nrows;
	return sift_f2s_overlay_rows(object_rows);
}

static inline bool
sift_pdel_idx_may_hit_part(const SiftPendDelIndex *px, const SiftPartDesc *d)
{
	return px != NULL && px->n > 0 && !sift_part_tid_excludes(d, px->tid_min, px->tid_max);
}

static inline bool
slab_time_slot_ok(const SiftF2ScopeParts *p, const SiftF2Rel *f, const SiftL0Bounds *b, int i, uint32 flag)
{
	const int64 u = p->sc->time_unit;

	if (f->spec.time_cols[i] - 1 != p->sc->time_leaf || (b->flags & flag) == 0)
		return true;
	return b->time_max[i] >= b->time_min[i] &&
		sift_scope_span_meets(&p->added_span, sift_scope_scale_time(b->time_min[i], u), sift_scope_scale_time(b->time_max[i], u));
}

static bool
slab_meets_span(const SiftF2ScopeParts *p, const SiftF2Rel *f, const SiftPartTailView *tail, const SiftF2KeySet *ks)
{
	if (!sift_f2_l0_bounds_wanted(tail, ks, NULL, sift_f2_spec_key_sig(&f->spec)))
		return false;
	if (p->added_span.all || p->sc->time_leaf < 0 || tail->l0_bounds.flags == 0)
		return true;
	return slab_time_slot_ok(p, f, &tail->l0_bounds, 0, SIFT_L0B_HAS_TIME0) &&
		slab_time_slot_ok(p, f, &tail->l0_bounds, 1, SIFT_L0B_HAS_TIME1);
}

static bool
entry_meets_span(const SiftF2ScopeParts *p, const SiftF2Rel *f, const SiftPartitionEntry *e, const SiftPartTailView *tail)
{
	if (p->added_span.all || p->sc->time_leaf < 0)
		return true;
	for (int i = 0; i < SIFT_MANIFEST_TIME_COLS; i++)
	{
		uint32		flag = i == 0 ? SIFT_PARTENTRY_HAS_TIME0 : SIFT_PARTENTRY_HAS_TIME1;

		if (f->spec.time_cols[i] - 1 == p->sc->time_leaf && (e->flags & flag))
		{
			const int64 u = p->sc->time_unit;
			const uint32 dirty = i == 0 ? SIFT_CDLA_DIRTY_TIME0 : SIFT_CDLA_DIRTY_TIME1;

			if (tail->has_col_delta && (tail->col_delta.flags & dirty))
				return true;

			if (e->time_max[i] < e->time_min[i] ||
				!sift_scope_span_meets(&p->added_span, sift_scope_scale_time(e->time_min[i], u), sift_scope_scale_time(e->time_max[i], u)))
				return false;
		}
	}
	return true;
}

static uint64
unsettled_part_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, FullTransactionId xmin, uint64 budget)
{
	const SiftGranuleDesc *dir = sift_f2s_slot_gdir(p, s);
	SiftPart   *part = sift_f2s_slot_part(p, s);
	uint64		unseen = 0;

	for (uint32 off = 0; off < s->ng && unseen <= budget; off++)
	{
		const uint32 g = s->phys_first + off;

		if (sift_vis_granule_inserts_settled(&s->d, &dir[g], xmin))
			continue;
		MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));
		SiftRowVer *vers = sift_part_read_vers(p->rel, part, dir, g);

		MemoryContextSwitchTo(old);
		for (uint32 r = 0; r < dir[g].nrows && unseen <= budget; r++)
			unseen += !sift_vis_inserted_cached(&p->xc, vers[r].xmin, vers[r].cmin);
	}
	return unseen;
}

/* Prune partitions by span/keys/read-mask before counting pending deletes, cap by max_rows, and mark s->unseen per-part by TID overlap */
static bool
load_partitions(SiftF2ScopeParts *p, const SiftManifestRead *mr, const SiftScopeMeta *m, uint64 max_rows, uint64 *rows)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, load_partitions_visits, count));
	const FullTransactionId xmin = sift_vis_snap_xmin(p->snap);
	const SiftF2Rel f = sift_f2_store_rel(p->store);
	SiftF2KeySet ks;
	bool		ks_empty = false,
				ok = true;
	const bool	use_ks = sift_f2s_added_keyset(p, mr, &f, &ks, &ks_empty);
	const SiftScopeReadMask *mask = NULL;
	const bool	have_mask = p->nfkeys > 0 && p->nchanged == 0 && m != NULL && (p->bridge_rows != 0 || sift_f2s_pend_need_mask(p, mr));
	bool	   *wanted = palloc0(Max(mr->n, 1));
	uint64		npend = p->bridge_rows, eligible = 0;
	SiftGenMap	part_at;

	*rows = 0;
	p->read_slab = palloc0(Max(mr->n, 1));
	sift_f2s_gen_map_init(&part_at, (uint32) mr->n);
	for (int k = 0; k < mr->n; k++)
		sift_f2s_gen_map_put(&part_at, mr->entries[k].part_id + 1, (uint32) k);
	if (have_mask)
	{
		mask = sift_f2s_keys_mask(p, &p->added_span);
		for (int i = 0; i < p->n + p->nadd; i++)
		{
			uint32		k;

			if (sift_f2s_gen_map_find(&part_at, p->s[i].part_id + 1, &k) &&
				(i >= p->n || sift_rmask_want_span(mask, p->s[i].base, p->s[i].ng)))
				wanted[k] = true;
		}
	}
	else
		memset(wanted, true, mr->n);
	for (int k = 0; ok && k < mr->n; k++)
	{
		const SiftPartitionEntry *e = &mr->entries[k];
		int			ndead = 0;
		const SiftPartTailView *tail = &p->tails[k];
		const bool	keys = !sift_scope_span_empty(p->added_span) && !ks_empty && (!use_ks || sift_f2_entry_overlaps(e, &ks));

		p->read_slab[k] = keys && slab_meets_span(p, &f, tail, use_ks ? &ks : NULL);
		wanted[k] = keys && (wanted[k] || tail->has_col_delta) && entry_meets_span(p, &f, e, tail);
		if (!wanted[k] && !p->read_slab[k])
			continue;
		uint64	   *dead = sift_f2_pending_dead_head(p->rel, e->part_id, p->tails[k].pd_head, p->snap, &ndead);

		npend += ndead;
		p->px_part[k] = sift_pdel_idx_chain(dead, ndead, NULL);
		p->px_built[k] = true;
		/* MEM[MEM-SCOPE-07]: partition slabs stream one at a time in added_open (was all mr->n resident) */
		if (dead != NULL)
			pfree(dead);
		ok = npend <= max_rows;
	}
	for (int i = 0; ok && i < p->n + p->nadd; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		const bool	settled = sift_vis_part_inserts_settled(&s->d, xmin);
		uint32		k;

		if (!sift_f2s_gen_map_find(&part_at, s->part_id + 1, &k))
		{
			s->partition = -1;
			continue;
		}
		s->partition = k;
		s->pruned = !wanted[k] || (use_ks && !sift_f2_part_overlaps(&s->d, &ks));
		if (s->pruned)
			continue;
		eligible += s->d.nrows;
		const bool	pending_hits = p->px_part[k] != NULL && (p->tails[k].has_col_delta ||
															sift_pdel_idx_may_hit_part(p->px_part[k], &s->d));
		const bool	px_hits = pending_hits || s->bridge_dead != NULL;

		s->px = sift_f2s_slot_pending(p, s, pending_hits ? p->px_part[k] : NULL);
		if (i >= p->n)
		{
			s->unseen = px_hits || !settled;
			*rows += s->d.nrows;
		}
		else if (!settled && (!have_mask || sift_rmask_want_span(mask, s->base, s->ng)))
		{
			uint64		unseen = unsettled_part_rows(p, s, xmin, max_rows - Min(*rows, max_rows));

			*rows += unseen;
			s->unseen = px_hits || unseen > 0;
		}
		else
			s->unseen = px_hits;
		ok = *rows <= max_rows;
	}
	pfree(wanted);
	if (!ok)
		SIFT_XS_WHY(fallback, "overlay row limit exceeded");
	return ok && sift_f2s_replacements(p, max_rows, eligible);
}

static void
add_unnamed_slot(SiftF2ScopeParts *p, const SiftPartDesc *d, uint64 part_id, const SiftPendDelIndex *dead)
{
	SiftPart   *part = d->ngranules == 0 ? sift_part_open_desc(p->rel, d, (uint32) part_id) : NULL;
	uint32		ng = part != NULL ? part->hdr.ngranules : d->ngranules;

	if (ng == 0)
		return;
	if (p->n + p->nadd == p->cap)
		p->s = repalloc(p->s, (p->cap = Max(p->cap * 2, 16)) * sizeof(SiftF2ScopeSlot));
	p->s[p->n + p->nadd++] = (SiftF2ScopeSlot) {.part_gen = d->part_gen,.part_id = part_id,.d = *d,.ng = ng,.part = part,.bridge_dead = dead};
}

/* The parts of the manifest the summary does not name, after the ones it does */
static void
add_unnamed_parts(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m)
{
	SiftGenMap	named;
	uint32		nbu = 0,
				at;
	const SiftBridgeUnnamed *bu;

	sift_f2s_meta_map(m, &named);
	for (int k = 0; k < plan->npartitions; k++)
		for (int j = 0; j < plan->partlists[k].nparts; j++)
			if (!sift_f2s_gen_map_find(&named, plan->partlists[k].parts[j].part_gen, &at) &&
				!sift_f2s_bridge_is_replacement(p, plan->partlists[k].parts[j].part_gen))
				add_unnamed_slot(p, &plan->partlists[k].parts[j], plan->partitions[k].part_id, NULL);
	bu = sift_f2s_bridge_unnamed(p, &nbu);
	for (uint32 i = 0; i < nbu; i++)
		if (!sift_f2s_bridge_is_replacement(p, bu[i].desc.part_gen))
			add_unnamed_slot(p, &bu[i].desc, bu[i].part_id, bu[i].dead);
}

static bool slot_paths_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s);

/* The rows of granule g the key set owns, its gone rows never decoded, each member tested once */
static bool
added_part_granule(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, bool *checked)
{
	SiftScopeRows r = {0},
				selected = {0};
	uint16		live[SIFT_GRANULE_ROWS] = {0},
				rows[SIFT_GRANULE_ROWS] = {0};
	const uint16 *gone;
	const uint32 ngone = sift_f2s_granule_excl(p, s, g, &gone);
	uint32		nlive = 0,
				n = 0;
	int64	   *members;
	MemoryContext old;

	for (uint32 i = 0, nrows = ngone > 0 ? sift_f2s_slot_gdir(p, s)[g].nrows : 0; i < nrows; i++)
		if (!sift_f2s_has_row(gone, ngone, i))
			live[nlive++] = i;
	if (ngone > 0 && nlive == 0)
		return true;
	old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));
	sift_f2s_decode_cols(p, s, g, ngone > 0 ? live : NULL, nlive, SIFT_F2S_NEED_MEMBER, &r);
	members = palloc(Max(r.n, 1) * sizeof(*members));
	for (uint32 i = 0; i < r.n; i++)
		if ((r.excluded == NULL || !r.excluded[i]) && !r.member_null[i] &&
			(a->only_keys == NULL || sift_f2s_owns_any(p, r.member[i], p->fkeys, p->nfkeys)))
		{
			Assert(n < lengthof(rows));
			members[n] = r.member[i];
			rows[n++] = ngone > 0 ? live[i] : i;
		}
	MemoryContextSwitchTo(old);
	if (n == 0)
		return true;
	if (!*checked && !slot_paths_exact(p, s))
		return false;
	*checked = true;
	MemoryContextSwitchTo(p->gcx);
	selected.want_extra = a->want_rings && p->sc->nrings > 1 ? (uint8) ((1U << (p->sc->nrings - 1)) - 1) : 0;
	sift_f2s_decode_cols(p, s, g, rows, n, SIFT_F2S_NEED_ALL & ~SIFT_F2S_NEED_MEMBER, &selected);
	selected.member = members;
	selected.member_null = palloc0(n);
	MemoryContextSwitchTo(old);
	sift_f2s_rowset_room(a, n);
	for (uint32 i = 0; i < n; i++)
		rowset_put(a, &selected, i, rows[i]);
	return true;
}

void
sift_f2s_prime_slots(SiftF2ScopeParts *p, int first, int end, const SiftScopeReadMask *mask, bool gone)
{
	const SiftPartDesc *parts[SIFT_TIER_FETCH_BATCH];
	int			n = 0;

	for (int i = first; i < end; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];

		if (s->pruned || s->part != NULL || !(s->d.ext_flags & SIFT_PART_EXT_REMOTE) ||
			(gone && !s->dirty && !p->need_summary_excl) || (mask != NULL && i < p->n && !sift_rmask_want_span(mask, s->base, s->ng)))
			continue;
		Assert(n < lengthof(parts));
		parts[n++] = &s->d;
	}
	if (n > 1)
		sift_tier_host_prime(p->rel, parts, n);
}

static bool
granule_in_added_span(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g)
{
	SiftZone	z;

	if (p->added_span.all || p->sc->time_leaf < 0)
		return true;
	z = sift_f2s_slot_zone(p, s, p->sc->time_leaf, g);
	return !(z.flags & SIFT_ZONE_NONE) && sift_scope_span_meets(&p->added_span, sift_scope_scale_time(z.min, p->sc->time_unit), sift_scope_scale_time(z.max, p->sc->time_unit));
}

static bool
added_parts_rows(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p)
{
	for (int i = p->n; i < p->n + p->nadd; i++)
	{
		bool		checked = false;
		const uint32 first = a->n;
		SiftSlabCacheKey key = {0};

		if (p->s[i].pruned)
			continue;
		SIFT_XS_ADD(added_parts, 1);
		if (sift_f2s_added_part_cached(a, p, i, &key))
			continue;
		if ((i - p->n) % SIFT_TIER_FETCH_BATCH == 0)
			sift_f2s_prime_slots(p, i, Min(p->n + p->nadd, i + SIFT_TIER_FETCH_BATCH), NULL, false);
		for (uint32 g = 0; g < p->s[i].ng; g++)
		{
			if (!granule_in_added_span(p, &p->s[i], g))
				continue;
			a->cur_slot = i;
			a->cur_g = g;
			if (!added_part_granule(a, p, &p->s[i], g, &checked))
				return false;
		}
		if (key.part_gen != 0)
			sift_f2s_cache_added_part(a, p, &p->s[i], &key, first);
	}
	return true;
}

static struct SiftF2ScopeRowSet *
added_open(SiftF2ScopeParts *p, const SiftManifestRead *mr, MemoryContext cx, uint64 rows, uint64 max_rows, bool *ok)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	struct SiftF2ScopeRowSet *a = p->added;

	*ok = true;
	if (p->nadd > 0)
	{
		if (a == NULL)
			a = sift_f2s_rowset_new(p, true);
		*ok = added_parts_rows(a, p);
	}
	for (int k = 0; *ok && k < mr->n; k++)
	{
		if (!p->read_slab[k])
			continue;
		*ok = sift_f2s_added_slab_cached(&a, p, &mr->entries[k], &p->tails[k], p->px_part[k], cx, &rows, max_rows);
	}
	if (*ok && a != NULL && a->n > 0)
		sift_f2s_rowset_finish(p, a);
	MemoryContextSwitchTo(old);
	return *ok && a != NULL && a->n > 0 ? a : NULL;
}

static bool
slot_paths_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;

	if (p->excl_leaf >= 0 && sift_f2s_is_table(p->store))
	{
		int			phys = sift_f2s_slot_phys(p, s, p->excl_leaf);

		if (phys < 0 || (s->map != NULL && s->map->mode[p->excl_leaf] != SIFT_CMAP_DIRECT) || !sift_f2s_slot_leaf_exact(p, s, phys))
			return false;
	}
	for (int j = 0; p->map_meas != 0 && j < maps->n; j++)
		if (p->map_meas >> maps->entry[j].slot & 1 && !sift_f2s_map_part_exact(p, s, &maps->entry[j]))
			return false;
	if (p->list_meas != 0 && !sift_f2s_list_part_exact(p, s, p->list_meas))
		return false;
	if (p->need_complete_maps && !sift_f2s_maps_slot_complete(p, s))
		return false;
	for (int j = 0; j < p->sc->shape.nmeas; j++)
		if ((p->path_meas >> j) & 1 && !sift_f2s_leaf_path_exact(p, s, p->sc->meas_leaf[j]))
			return false;
	return true;
}

static bool
part_paths_exact(SiftF2ScopeParts *p)
{
	const SiftScopeSpan all = SIFT_SPAN_ALL;
	const SiftScopeReadMask none = {0}, *mask;
	bool		exact = true;

	if (p->path_meas == 0 && p->map_meas == 0 && p->list_meas == 0 && (p->excl_leaf < 0 || !sift_f2s_is_table(p->store)))
		return true;
	mask = p->nfkeys != 0 ? sift_f2s_keys_mask(p, &all) : &none;
	for (int i = 0; exact && i < p->n; i++)
	{
		if (i % SIFT_TIER_FETCH_BATCH == 0)
			sift_f2s_prime_slots(p, i, Min(p->n, i + SIFT_TIER_FETCH_BATCH), mask, false);
		if (!p->s[i].pruned && p->s[i].part_gen != 0 && sift_rmask_want_span(mask, p->s[i].base, p->s[i].ng))
			exact = slot_paths_exact(p, &p->s[i]);
	}
	return exact;
}

bool
sift_f2s_overlay_open(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m)
{
	const SiftManifestRead mr = {.entries = plan->partitions,.n = plan->npartitions,.version = plan->manifest_version};
	uint64		rows;
	const uint64 cap = sift_f2s_overlay_cap(p);
	bool		ok = true;

	p->live_overlay = true;
	sift_f2s_parts_visibility_begin(p, plan);
	add_unnamed_parts(p, plan, m);
	if (!load_partitions(p, &mr, m, cap, &rows) || !part_paths_exact(p))
		return false;
	p->added = added_open(p, &mr, GetMemoryChunkContext(p), rows, cap, &ok);
	return ok;
}
