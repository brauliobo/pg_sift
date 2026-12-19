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
void
sift_f2s_rowset_put(struct SiftF2ScopeRowSet *a, const SiftScopeRows *r, uint32 i, uint32 row)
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
		sift_f2s_rowset_put(a, r, i, row);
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

