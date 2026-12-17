/*
 * col/f2/agg/scope/topn.c - the newest rows of a scope key (ORDER BY the ring leaf DESC [, a tie leaf] LIMIT n over the facts of the key) from the summary: the entries of the ring of the key, the
 * rows the summary lacks (a slab, a part it does not name) that the snapshot sees and the key owns, and for pair edits the members the key lost and gained. The rows come out as the cells of the
 * leaves the tuples of the scan are made of.
 */
/* check-memory: allow-allocs the rows follow the limit of one statement and the rows of one key that a slab or a part the summary lacks holds, at most a read keeps */
#include "postgres.h"

#include "core/page_io.h"

#include "col/f2/agg/scope/int.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "col/f2/scope/scope.h"
#include "core/cmp.h"
#include "core/hash.h"

typedef struct TopRow
{
	int64		time;
	int64		tie;
	int64		key;
	int			seq;
	bool		added;
	SiftScopeNewest ring;
	SiftF2ScopeAdded add;
} TopRow;

typedef struct TopOrder
{
	bool		tie_desc;
} TopOrder;

static int
top_cmp(const void *a, const void *b, void *arg)
{
	const TopRow *x = a,
			   *y = b;

	if (x->time != y->time)
		return x->time > y->time ? -1 : 1;
	if (x->tie != y->tie)
		return (x->tie < y->tie) != ((const TopOrder *) arg)->tie_desc ? -1 : 1;
	return x->seq - y->seq;
}

/* The entries of the ring that the key still owns: the members whose pairs changed may have left it */
static int
owned_rows(SiftF2Scope *sc, int64 key, SiftScopeNewest *rows, int n)
{
	SiftF2ScopeCell *m = palloc(Max(n, 1) * sizeof(SiftF2ScopeCell));
	int			w = 0;

	sift_f2_scope_cells(sc, rows, n, &sc->member_leaf, 1, m);
	for (int i = 0; i < n; i++)
		if (sift_f2_scope_owns_cell(sc, &m[i], key))
			rows[w++] = rows[i];
	pfree(m);
	return w;
}

/* Can a member the key gained since the summary has a row that ranks among the first limit (newer than cut)? The members the pairs say it gained, or may have gained when a node cannot tell */
static bool
gained_rank(SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, int64 cut)
{
	SiftScopeEdit ed;
	const int64 *gained;
	uint32		n;
	SiftScopeCubeAcc *cubes;
	bool	   *has;
	bool		rank = false;

	sift_scope_overlay_classify(&sc->meta, root, key, &sc->entity, sc->changed, NULL, sc->nchanged, &ed);
	gained = ed.exact ? ed.added : ed.own;
	n = ed.exact ? ed.nadded : ed.nown;
	cubes = palloc(SIFT_SCOPE_MEMBERS_BATCH * sizeof(SiftScopeCubeAcc));
	has = palloc0(SIFT_SCOPE_MEMBERS_BATCH * sizeof(bool));
	for (uint32 from = 0; from < n && !rank; from += SIFT_SCOPE_MEMBERS_BATCH)
	{
		const uint32 nb = Min(SIFT_SCOPE_MEMBERS_BATCH, n - from);

		sc->entity.members_cubes(sc->entity.arg, gained + from, nb, SIFT_SPAN_ALL, cubes, has);
		for (uint32 i = 0; i < nb; i++)
			if (has[i])
			{
				rank |= cubes[i].has_time && cubes[i].time_max >= cut;
				sift_scube_free(&cubes[i]);
			}
	}
	pfree(cubes);
	pfree(has);
	sift_scope_edit_free(&ed);
	return rank;
}

/* Check whether excluded rows of root have zero NULL times without scanning all primary months */
static bool
excl_time_never_null(SiftF2Scope *sc, const SiftScopeL2Root *root)
{
	const uint32 key_ord = sift_scope_root_ordinal(&sc->meta, root);
	SiftScopeCubeAcc ex;
	uint64		ex_rows,
				in_years = 0;

	if (key_ord == UINT32_MAX || !sift_scope_excl_cube(&sc->meta, key_ord, SIFT_SCOPE_NO_MONTH, false, &ex))
		return true;
	ex_rows = ex.row_count;
	if (ex_rows == 0)
	{
		sift_scube_free(&ex);
		return true;
	}
	if (!ex.has_time)
	{
		sift_scube_free(&ex);
		return false;
	}
	{
		const int32 y0 = sift_scope_year_of(sift_scope_month_of(ex.time_min));
		const int32 y1 = sift_scope_year_of(sift_scope_month_of(ex.time_max));

		sift_scube_free(&ex);
		if (y1 - y0 >= 0 && y1 - y0 <= 200)
		{
			for (int32 yr = y0; yr <= y1 && in_years < ex_rows; yr++)
			{
				SiftScopeCubeAcc yc;

				if (sift_scope_excl_year_cube(&sc->meta, key_ord, yr, false, &yc))
				{
					in_years += yc.row_count;
					sift_scube_free(&yc);
				}
			}
			if (in_years == ex_rows)
				return true;
		}
	}
	/* Fallback for sparse excluded months if year rollups were absent */
	if (in_years == 0)
	{
		int32	   *em = NULL;
		const uint32 nem = sift_scope_excl_months(&sc->meta, key_ord, &em);
		uint64		in_m = 0;

		for (uint32 i = 0; i < nem && in_m < ex_rows; i++)
		{
			SiftScopeCubeAcc mc;

			if (sift_scope_excl_cube(&sc->meta, key_ord, em[i], false, &mc))
			{
				in_m += mc.row_count;
				sift_scube_free(&mc);
			}
		}
		if (em != NULL)
			pfree(em);
		return in_m == ex_rows;
	}
	return false;
}

static bool
excl_timed(SiftF2Scope *sc, const SiftScopeL2Root *root, bool excl)
{
	return !excl || sc->meta.excl.len == 0 || excl_time_never_null(sc, root);
}

bool
sift_f2_scope_known_timed(SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, bool excl)
{
	return root != NULL && sc->nchanged == 0 && (root->flags & SIFT_L2_NULL_TIME_KNOWN) && !(root->flags & SIFT_L2_HAS_NULL_TIME) &&
		!sift_f2_scope_added_null_time(sc, key) && excl_timed(sc, root, excl);
}

/* Every row of the key the snapshot sees has a time, the order leaf of ring 0, which no ring keeps a NULL of: the months of the key hold all its rows */
static bool
time_never_null(SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, bool stored)
{
	SiftScopeQueryNeeds q = {
		.month = SIFT_SCOPE_NO_MONTH,
		.has_need = true,
		.need = sift_f2_scope_need(sc),
		.unfiltered_excl = !stored && (sc->meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0
	};
	SiftScopeCubeAcc c;
	int32	   *months;
	uint32		nm;
	uint64		all,
				in_months = 0;
	bool		exact;
	bool		dual_unfiltered = !stored && (sc->meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) && !(sc->meta.hdr.flags & SIFT_SMETA_NULL_FILTERED);

	if (root == NULL || (stored && sc->nchanged > 0))
		return false;
	if (sc->nchanged == 0 && (root->flags & SIFT_L2_NULL_TIME_KNOWN))
	{
		if ((root->flags & SIFT_L2_HAS_NULL_TIME) || sift_f2_scope_added_null_time(sc, key))
			return false;
		if (excl_timed(sc, root, dual_unfiltered))
			return true;
	}
	if (stored && sc->entity.added_cube != NULL)
		return false;
	if (stored)
		all = root->row_count;
	else
	{
		if (!sift_f2_scope_key_cube(sc, key, &q, &c, &exact))
			return exact;
		all = c.row_count;
		sift_scube_free(&c);
	}
	nm = sift_scope_months_live(&sc->meta, root, &sc->entity, &months);
	for (uint32 i = 0; i < nm && in_months < all; i++)
	{
		q.month = months[i];
		if (!(stored ? sift_scope_key_cube_mask(&sc->meta, root, q.month, (SiftScopeNeedMask) {0}, &c) : sift_f2_scope_key_cube(sc, key, &q, &c, &exact)))
			continue;
		in_months += c.row_count;
		sift_scube_free(&c);
	}
	pfree(months);
	return in_months == all;
}

/* The ties of the value the ring was cut at, in place of the rows with it: the rows to order by the tie leaf; the rows kept, or -1 when the ring holds fewer than it should */
static SiftScopeNewest *
ring_with_ties(SiftF2Scope *sc, const SiftScopeL2Root *root, int ring, SiftScopeNewest *rows, int n, int *total)
{
	SiftScopeNewest *ties,
			   *flat;
	int			keep = 0;
	const int	nties = (int) sift_scope_ring_ties(&sc->meta, root, ring, rows[n - 1].time, &sc->entity, &ties);

	while (rows[keep].time != rows[n - 1].time)
		keep++;
	*total = keep + nties;
	if (*total < n)
		return NULL;
	flat = palloc(*total * sizeof(SiftScopeNewest));
	memcpy(flat, rows, keep * sizeof(SiftScopeNewest));
	memcpy(flat + keep, ties, nties * sizeof(SiftScopeNewest));
	return flat;
}

/* The cells of the leaves of the first have rows, in order: the rows of the ring and those of the slabs and parts the summary lacks are read from their own places */
static bool
topn_cells(SiftF2Scope *sc, const TopRow *c, int have, const int *leaves, int nleaves, SiftF2ScopeCell **out, int *nout)
{
	SiftScopeNewest *rr = palloc(Max(have, 1) * sizeof(SiftScopeNewest));
	SiftF2ScopeAdded *aa = palloc(Max(have, 1) * sizeof(SiftF2ScopeAdded));
	SiftF2ScopeCell *cr = palloc(Max(have, 1) * nleaves * sizeof(SiftF2ScopeCell)),
			   *ca = palloc(Max(have, 1) * nleaves * sizeof(SiftF2ScopeCell));
	int			ir = 0,
				ia = 0;

	for (int i = 0; i < have; i++)
		if (c[i].added)
			aa[ia++] = c[i].add;
		else
			rr[ir++] = c[i].ring;
	sift_f2_scope_cells(sc, rr, ir, leaves, nleaves, cr);
	sift_f2_scope_added_cells(sc, aa, ia, leaves, nleaves, ca);
	*out = palloc(Max(have, 1) * nleaves * sizeof(SiftF2ScopeCell));
	ir = ia = 0;
	for (int i = 0; i < have; i++)
		memcpy(*out + i * nleaves, c[i].added ? ca + (ia++) * nleaves : cr + (ir++) * nleaves, nleaves * sizeof(SiftF2ScopeCell));
	*nout = have;
	return true;
}

static bool
topn_refuse(const char **why, const char *reason)
{
	*why = reason;
	return false;
}

#define TOPN_WINDOW_READ_MAX	4096

/*
 * The live rows of the key in [lo, hi] from the newest down: at least want of them, or all when the read passed lo or the last row of the key (*complete); the rows above hi are read and
 * dropped, at most TOPN_WINDOW_READ_MAX in all. *tie_at_cut: the last row read is in the window and a live row not read has its value
 */
static int
window_rows(SiftF2Scope *sc, const SiftScopeL2Root *root, int ring, int want, int64 lo, int64 hi, bool *tie_at_cut, SiftScopeNewest **rows, bool *complete)
{
	for (uint32 req = want;; req *= 4)
	{
		uint32		from_ring;
		int			n,
					in = 0;

		*rows = palloc(req * sizeof(SiftScopeNewest));
		n = (int) sift_scope_latest_ring(&sc->meta, root, ring, req, false, &sc->entity, *rows, &from_ring, tie_at_cut);
		*complete = n < (int) req || (n > 0 && (*rows)[n - 1].time < lo);
		for (int i = 0; i < n; i++)
			if ((*rows)[i].time >= lo && (*rows)[i].time <= hi)
				(*rows)[in++] = (*rows)[i];
		if (*complete || in >= want || req * 4 > TOPN_WINDOW_READ_MAX)
		{
			if (tie_at_cut != NULL)
				*tie_at_cut &= in > 0 && (*rows)[in - 1].time == (*rows)[n - 1].time;
			return in;
		}
		pfree(*rows);
	}
}

/* The newest rows of one key, or false with *why the reason the join answers instead */
static bool
topn_collect_key(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w, int ring, int64 key, int tie_leaf, TopRow **rows_out, int *have_out, const char **why)
{
	const SiftScopeL2Root *root = sift_scope_l2_find(&sc->meta, key, &(SiftScopeL2Root) {0});
	const bool	edited = sc->nchanged > 0;
	const bool	excluded = sp->excl_col > 0;
	const int	want = edited ? sp->limit * 2 : sp->limit;
	const int64 lo = w->ranged ? w->lo : PG_INT64_MIN,
				hi = w->ranged && !w->hi_max ? w->hi - 1 : PG_INT64_MAX;
	SiftScopeNewest *rows = NULL;
	SiftF2ScopeAdded *added = NULL;
	TopRow	   *c;
	TopOrder	order = {sp->tie_desc};
	uint32		nadded = 0;
	int			n = 0,
				total,
				have,
				nr = 0;
	bool		tie_at_cut = false,
				complete = true,
				not_null;
	SiftScopeNewest *flat;
	SiftF2ScopeCell *tr = NULL,
			   *ta = NULL;

	if (w->ranged && ring != 0)
		return topn_refuse(why, "a window of the facts is read from the ring of their time leaf alone");
	not_null = w->ranged || sp->leaf_not_null || (ring == 0 && sp->nulls_first && time_never_null(sc, root, key, excluded));
	if (!sift_scope_ring_serves(&sc->meta, ring, sp->nulls_first, not_null))
		return topn_refuse(why, "a row of the key may have a NULL order value, which sorts first");
	if (ring != 0 && edited && sift_f2_scope_added_rank(sc, key, ring, sp->limit, NULL))
		return topn_refuse(why, "rows the summary lacks rank among the newest of a ring the pair edits leave unchecked");
	if (root != NULL && w->ranged && hi < PG_INT64_MAX && ring == 0 && !edited &&
		!sift_f2_scope_meta_topk_in_reach(&sc->meta, &key, 1, hi, want))
		return topn_refuse(why, "the rows of the key above the window are more than a read of its ring takes");
	if (root != NULL)
		n = window_rows(sc, root, ring, want, lo, hi, sp->tie_col > 0 ? &tie_at_cut : NULL, &rows, &complete);
	if (!complete && n < want)
		return topn_refuse(why, "the rows of the key above the window are more than a read of its ring takes");
	flat = rows;
	total = n;
	if (sp->tie_col > 0 && n > 0 && tie_at_cut && (flat = ring_with_ties(sc, root, ring, rows, n, &total)) == NULL)
		return topn_refuse(why, "the ring keeps fewer of the rows tied at its cut than the limit needs");
	if (edited && total > 0)
		total = owned_rows(sc, key, flat, total);
	if (edited && !complete && total < sp->limit)
		return topn_refuse(why, "the members the key lost since the summary leave its ring short of the limit");
	if ((nadded = sift_f2_scope_added_top_ring(sc, key, ring, sp->limit, lo, hi, &added)) == UINT32_MAX)
		return topn_refuse(why, "the rows the summary lacks at the cut of the key exceed the overlay limit");
	c = palloc(Max(total + nadded, 1) * sizeof(TopRow));
	if (sp->tie_col > 0)
	{
		tr = palloc(Max(total, 1) * sizeof(SiftF2ScopeCell));
		ta = palloc(Max(nadded, 1) * sizeof(SiftF2ScopeCell));
		sift_f2_scope_cells(sc, flat, total, &tie_leaf, 1, tr);
		sift_f2_scope_added_cells(sc, added, (int) nadded, &tie_leaf, 1, ta);
	}
	for (int i = 0; i < total; i++)
	{
		if (tr != NULL && tr[i].isnull)
			return topn_refuse(why, "a row of the key has a NULL tie value");
		c[nr] = (TopRow) {.time = flat[i].time,.tie = tr != NULL ? tr[i].i : 0,.key = key,.seq = nr,.ring = flat[i]};
		nr++;
	}
	for (uint32 i = 0; i < nadded; i++)
	{
		if (ta != NULL && ta[i].isnull)
			return topn_refuse(why, "a row of the key has a NULL tie value");
		c[nr] = (TopRow) {.time = added[i].time,.tie = ta != NULL ? ta[i].i : 0,.key = key,.seq = nr,.added = true,.add = added[i]};
		nr++;
	}
	qsort_arg(c, nr, sizeof(TopRow), top_cmp, &order);
	have = Min(nr, sp->limit);
	if (have != sp->limit && !not_null)
		return topn_refuse(why, "the key has fewer rows than the limit, and rows with a NULL order value may follow");
	if (edited && gained_rank(sc, root, key, have == sp->limit ? c[have - 1].time : PG_INT64_MIN))
		return topn_refuse(why, "a member the key gained since the summary has rows among the newest");
	*rows_out = c;
	*have_out = have;
	return true;
}

typedef struct TopStream
{
	const TopRow *rows;
	int			n;
	int			at;
} TopStream;

static inline bool
stream_better(const TopOrder *order, const TopStream *a, const TopStream *b)
{
	return top_cmp(&a->rows[a->at], &b->rows[b->at], (void *) order) < 0;
}

SIFT_DEFINE_HEAP(stream_heap, TopStream, const TopOrder *, stream_better)

typedef struct TopSeenKey
{
	bool		used;
	bool		added;
	uint64		a;
	uint32		b;
} TopSeenKey;

static bool
top_seen_insert(TopSeenKey *seen, uint32 mask, const TopRow *w)
{
	const uint64 a = w->added ? (((uint64) w->add.src << 32) | w->add.g) : w->ring.gidx;
	const uint32 b = w->added ? w->add.row : w->ring.row_ord;
	uint32		h = (uint32) sift_fmix64(a ^ ((uint64) b << 1) ^ (w->added ? 1U : 0U)) & mask;

	while (seen[h].used)
	{
		if (seen[h].added == w->added && seen[h].a == a && seen[h].b == b)
			return false;
		h = (h + 1) & mask;
	}
	seen[h] = (TopSeenKey) {.used = true,.added = w->added,.a = a,.b = b};
	return true;
}

bool
sift_agg_scope_topn_multi(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys,
						  int tie_leaf, const int *leaves, int nleaves,
						  SiftF2ScopeCell **out, int64 **keys_out, int *nout, const char **why)
{
	const int	ring = sift_f2_scope_ring_of(sc, sp->ring_col);
	TopOrder	order = {sp->tie_desc};
	TopStream  *heap;
	TopRow	   *merged;
	TopSeenKey *seen = NULL;
	uint32		seen_mask = 0;
	int			nh = 0,
				have = 0;

	if (!sift_f2_scope_rings(sc))
		SIFT_CORRUPT(sc->rel, "The summary of scope %d is damaged.", sp->ord);
	if (ring < 0 || nkeys > SCOPE_TOPK_MAX_KEYS)
		return topn_refuse(why, ring < 0 ? "the summary keeps no ring of the order column" : "more keys than one top-N merges");
	if (nkeys == 0 || w->empty)
	{
		*out = NULL;
		*keys_out = NULL;
		*nout = 0;
		return true;
	}
	heap = palloc(nkeys * sizeof(TopStream));
	for (uint32 k = 0; k < nkeys; k++)
	{
		TopRow	   *kr = NULL;
		int			kn = 0;

		if (!topn_collect_key(sc, sp, w, ring, keys[k], tie_leaf, &kr, &kn, why))
			return false;
		if (kn > 0)
			heap[nh++] = (TopStream) {.rows = kr,.n = kn,.at = 0};
	}
	stream_heap_heapify(heap, (size_t) nh, &order);
	if (sp->once && nh > 1)
	{
		uint32		cap = 32;

		while (cap < (uint32) Max(sp->limit, 1) * 4)
			cap *= 2;
		seen = palloc0(cap * sizeof(TopSeenKey));
		seen_mask = cap - 1;
	}
	merged = palloc(Max(sp->limit, 1) * sizeof(TopRow));
	*keys_out = palloc(Max(sp->limit, 1) * sizeof(int64));
	while (nh > 0 && have < sp->limit)
	{
		const TopRow win = heap[0].rows[heap[0].at++];

		if (heap[0].at >= heap[0].n)
			heap[0] = heap[--nh];
		if (nh > 0)
			stream_heap_sift_down(heap, 0, (size_t) nh, &order);
		if (seen != NULL && !top_seen_insert(seen, seen_mask, &win))
			continue;
		merged[have] = win;
		(*keys_out)[have] = win.key;
		have++;
	}
	if (seen != NULL)
		pfree(seen);
	if (nleaves == 0)
	{
		*out = NULL;
		*nout = have;
		return true;
	}
	return topn_cells(sc, merged, have, leaves, nleaves, out, nout);
}
