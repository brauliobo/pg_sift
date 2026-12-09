/*
 * col/f2/scope/over_delta.c - MVCC-safe cross-query mini-delta caches for Format 2.0 Scope v2:
 *   1. Per-L0-slab live-row + extra-ring cache (avoids repeated heapref fetches on warm queries)
 *   2. Per-dirty-part DV mini-delta cache (MVCC-settled reuse across advancing snapshots & spans)
 *   3. Rebuilt object-live cube cache (for min/max/float/heavy-DV granule rebuilds)
 */
/* check-memory: allow-allocs bounded to one dirty part (<= SIFT_DV_PART_CACHE_MAX_ROWS) or one L0 micro-slab */
#include "postgres.h"

#include "access/xact.h"

#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/pend.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/slab.h"
#include "col/f2/part/vis.h"
#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/store/store.h"
#include "col/f2/scope/mem.h"
#include "col/f2/store/jsonb_path.h"
#include "col/f2/cube/span.h"

#define SIFT_DV_PART_CACHE_MAX_ROWS		16384U
#define SIFT_SLAB_CACHE_MAX_ROWS		16384U

static inline FullTransactionId
max_fxid(FullTransactionId a, FullTransactionId b)
{
	if (!FullTransactionIdIsValid(a))
		return b;
	if (!FullTransactionIdIsValid(b))
		return a;
	return FullTransactionIdFollows(a, b) ? a : b;
}

static inline uint64
mix64(uint64 h, uint64 v)
{
	h ^= v + UINT64_C(0x9E3779B97F4A7C15) + (h << 6) + (h >> 2);
	return h;
}

static const char *
snap_uncacheable(const SiftF2ScopeParts *p)
{
	return p->snap == NULL || p->snap->snapshot_type != SNAPSHOT_MVCC ? "not_mvcc" : TransactionIdIsValid(GetTopTransactionIdIfAny()) ? "in_xact_xid" :
		sift_f2s_mem_transient(p->sc->mem) ? "transient_codes" : NULL;
}

bool
sift_f2s_snap_cacheable(const SiftF2ScopeParts *p)
{
	const char *why = snap_uncacheable(p);

	SIFT_XS_WHY(bypass, why);
	return why == NULL;
}

static SiftChainStamp
slot_dv_stamp(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	if (!s->dv_stamp_read)
	{
		if (s->d.dv_blk == InvalidBlockNumber)
			s->dv_stamp = (SiftChainStamp) {0};
		else if ((s->d.flags & SIFT_PART_FLAG_DV_SETTLED) != 0)
			s->dv_stamp = (SiftChainStamp) {.lsn = 0,.count = s->d.ndead,.pages = 0,.max_xid = s->d.dv_max_xid};
		else
			s->dv_stamp = sift_dv_stamp(p->rel, s->d.dv_blk);
		s->dv_stamp_read = true;
	}
	return s->dv_stamp;
}

static SiftSlabCacheKey
added_part_key(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	const SiftChainStamp dv = slot_dv_stamp(p, s);

	return (SiftSlabCacheKey) {
		.locator = p->rel->rd_locator,.relhash = sift_f2_rel_hash(p->rel),.has_relhash = true,
		.part_id = s->part_id,.part_gen = s->part_gen,.dv_gen = s->d.dv_gen,.dv_lsn = dv.lsn,.dv_count = dv.count,.dv_pages = dv.pages,
		.ord = p->sc->ord,.meta_gen = p->pair_gen,.excl_leaf = p->excl_leaf,.need = p->need,
		.keyed = p->nfkeys > 0,.scope_key = p->nfkeys > 0 ? p->fkeys[0] : 0
	};
}

static bool
added_part_cacheable(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s)
{
	return s->d.level < 2 && s->d.nrows <= SIFT_SLAB_CACHE_MAX_ROWS &&
		s->px == NULL && !s->px_lazy && s->d.col_delta_blk == InvalidBlockNumber &&
		p->nchanged == 0 && p->nfkeys <= 1 && p->added_span.all && p->list_meas == 0 && p->map_meas == 0 &&
		sift_f2s_snap_cacheable(p);
}

bool
sift_f2s_added_part_cached(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, int slot, SiftSlabCacheKey *key)
{
	SiftF2ScopeSlot *s = &p->s[slot];
	const SiftSlabCacheEntry *c;
	SiftCachePin *pin;
	uint32		n;

	if (!added_part_cacheable(p, s))
		return false;
	*key = added_part_key(p, s);
	c = sift_scope_slab_cache_get(key, p->snap, sift_vis_snap_xmin(p->snap), &pin);
	if (c == NULL)
		return false;
	n = c->nrows;
	if (n > 0)
	{
		const uint32 at = a->n;

		sift_f2s_rowset_room(a, n);
#define COPY(col, cached) do { if ((cached) != NULL) memcpy((col) + at, cached, n * sizeof(*(col))); } while (0)
		COPY(a->member, c->member);
		COPY(a->g, c->granule);
		COPY(a->row, c->raw_row);
		COPY(a->tid, c->tid);
		COPY(a->time, c->time);
		COPY(a->time_null, c->time_null);
		for (int q = 1; q < c->nrings; q++)
		{
			COPY(a->ring[q - 1], c->ring[q - 1]);
			COPY(a->ring_null[q - 1], c->ring_null[q - 1]);
		}
		for (int d = 0; d < c->ndims; d++)
			COPY(a->dim[d], c->dim[d]);
		for (int m = 0; m < c->nmeas; m++)
		{
			COPY(a->meas[m], c->meas[m]);
			COPY(a->meas_null[m], c->meas_null[m]);
		}
#undef COPY
		for (uint32 i = 0; i < n; i++)
			a->src[at + i] = SIFT_F2S_SRC_PART | (uint32) slot;
		a->n += n;
	}
	sift_pin_cache_unpin(pin);
	return true;
}

void
sift_f2s_cache_added_part(const struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, const SiftSlabCacheKey *key, uint32 at)
{
	const FullTransactionId xmin = sift_vis_snap_xmin(p->snap);
	const FullTransactionId dv_xid = s->dv_stamp.max_xid;
	const bool settled = sift_vis_part_inserts_settled(&s->d, xmin) &&
		(s->d.dv_blk == InvalidBlockNumber || (s->d.flags & SIFT_PART_FLAG_DV_SETTLED) ||
		 (FullTransactionIdIsValid(dv_xid) && FullTransactionIdPrecedes(dv_xid, xmin)));
	SiftSlabCacheEntry v = {
		.nrows = a->n - at,.nmeas = a->shape.nmeas,.ndims = a->shape.ndims,.nrings = p->sc->nrings,.has_time = a->time != NULL,
		.member = a->member + at,.raw_row = a->row + at,.granule = a->g + at
	};

#define SLICE(dst, src) ((dst) = (src) == NULL ? NULL : (src) + at)
	SLICE(v.tid, a->tid);
	SLICE(v.time, a->time);
	SLICE(v.time_null, a->time_null);
	for (int q = 1; q < v.nrings; q++)
	{
		SLICE(v.ring[q - 1], a->ring[q - 1]);
		SLICE(v.ring_null[q - 1], a->ring_null[q - 1]);
	}
	for (int d = 0; d < v.ndims; d++)
		SLICE(v.dim[d], a->dim[d]);
	for (int m = 0; m < v.nmeas; m++)
	{
		SLICE(v.meas[m], a->meas[m]);
		SLICE(v.meas_null[m], a->meas_null[m]);
	}
#undef SLICE
	sift_scope_slab_cache_put(key, p->snap, settled, max_fxid(dv_xid, s->d.max_xid), &v);
}

/* ---- 1. MVCC-safe per-L0-slab mini-delta cache ---- */

static inline bool
row_in_span(const SiftF2ScopeParts *p, const SiftScopeSpan *span, const SiftRowBuf *rb, int r)
{
	const int	tl = p->sc->time_leaf;

	return span->all || tl < 0 || (!rb->isnull[tl][r] && sift_scope_span_has(span, sift_scope_scale_time(rb->i[tl][r], p->sc->time_unit), false));
}

static inline bool
slab_row_in_span(const SiftF2ScopeParts *p, const SiftRowBuf *rb, int r)
{
	return row_in_span(p, &p->added_span, rb, r);
}

static bool
slab_path_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, int m, const SiftScopeSpan *span)
{
	if (rb->tag == NULL || rb->tag[p->sc->meas_leaf[m]] == NULL)
		return true;
	for (int r = 0; r < rb->n; r++)
		if (row_in_span(p, span, rb, r) && !sift_f2_path_tag_exact(rb->tag[p->sc->meas_leaf[m]][r]))
			return false;
	return true;
}

/* The subset of want whose values in the span rows of slab rb a cube folds exactly */
static SiftSlabExact
slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, SiftSlabExact want, const SiftScopeSpan *span)
{
	SiftSlabExact x = {.path = want.path};

	for (int m = 0; m < p->sc->shape.nmeas; m++)
		if ((want.path >> m) & 1 && !slab_path_exact(p, rb, m, span))
			x.path &= ~(UINT32_C(1) << m);
	x.dim = sift_f2s_dims_slab_exact(p, rb, want.dim);
	x.map = sift_f2s_maps_slab_exact(p, rb, want.map, span) & sift_f2s_lists_slab_exact(p, rb, want.map, span);
	return x;
}

static inline SiftSlabExact
query_exact_need(const SiftF2ScopeParts *p)
{
	return (SiftSlabExact) {.path = p->path_meas,.dim = p->need.dim_mask,.map = p->map_meas | p->list_meas};
}

static inline bool
slab_exact_covers(SiftSlabExact have, SiftSlabExact need)
{
	return (need.path & ~have.path) == 0 && (need.dim & ~have.dim) == 0 && (need.map & ~have.map) == 0;
}

static SiftSlabExact
slab_exact_all(const SiftF2ScopeParts *p, const SiftRowBuf *rb)
{
	const SiftF2ScopeCfg *sc = p->sc;
	SiftSlabExact want = {.path = sc->path_meas,.dim = (UINT32_C(1) << sc->shape.ndims) - 1,.map = sc->list_slot_mask};

	for (int i = 0; sc->map_meas != NULL && i < sc->map_meas->n; i++)
		want.map |= UINT32_C(1) << sc->map_meas->entry[i].slot;
	return slab_exact(p, rb, want, &SIFT_SPAN_ALL);
}

uint8
sift_f2s_slab_meas_null(const SiftRowBuf *rb, int leaf, int r)
{
	if (!rb->isnull[leaf][r])
		return 0;
	return rb->tag != NULL && rb->tag[leaf] != NULL && !sift_f2_path_tag_exact(rb->tag[leaf][r]) ? SIFT_MEAS_ASIDE : 1;
}

static void
cache_slab_entry(SiftF2ScopeParts *p, const SiftPartitionEntry *e, BlockNumber l0_head, const SiftPendDelIndex *px,
				 const SiftRowBuf *rb, const SiftSlabCacheKey *key, bool settled, FullTransactionId settled_after)
{
	const SiftF2ScopeCfg *sc = p->sc;
	const int	nbase = sift_f2s_base_measures(sc);
	SiftSlabCacheEntry val = {0};
	uint32		n = 0;
	bool		has_t = false;

	if ((uint32) rb->n > SIFT_SLAB_CACHE_MAX_ROWS)
		return;
	val.nmeas = (uint16) nbase;
	val.ndims = sc->shape.ndims;
	val.nrings = (uint8) sc->nrings;
	val.has_time = sc->time_leaf >= 0;
	val.is_href = !sift_f2s_is_table(p->store) && sift_l0_slab_is_href(p->rel, e->part_id, l0_head);
	val.exact = slab_exact_all(p, rb);
	val.time_min = PG_INT64_MAX;
	val.time_max = PG_INT64_MIN;
	if (rb->n > 0)
	{
		const uint32 cap = (uint32) rb->n;

		val.member = palloc((Size) cap * sizeof(int64));
		val.tid = palloc((Size) cap * sizeof(uint64));
		val.raw_row = palloc((Size) cap * sizeof(uint32));
		if (val.has_time)
		{
			val.time = palloc((Size) cap * sizeof(int64));
			val.time_null = palloc(cap);
		}
		for (int q = 1; q < sc->nrings; q++)
		{
			val.ring[q - 1] = palloc((Size) cap * sizeof(int64));
			val.ring_null[q - 1] = palloc(cap);
		}
		for (int d = 0; d < sc->shape.ndims; d++)
			val.dim[d] = palloc((Size) cap * sizeof(int64));
		for (int m = 0; m < nbase; m++)
		{
			val.meas[m] = palloc((Size) cap * sizeof(int64));
			val.meas_null[m] = palloc(cap);
		}
		if (sc->mem != NULL)
			sift_f2s_mem_hold(sc->mem);
		for (int r = 0; r < rb->n; r++)
		{
			int64		member;

			if (!sift_vis_inserted_cached(&p->xc, rb->xmin[r], rb->cmin[r]) ||
				(px != NULL && sift_pdel_idx_has(px, rb->tid[r])) ||
				(p->excl_leaf >= 0 && !rb->isnull[p->excl_leaf][r]) ||
				!sift_f2s_mem_slab(sc, rb, r, &member) || !sift_f2s_predicate_slab(p, rb, r))
				continue;
			val.member[n] = member;
			val.tid[n] = rb->tid[r];
			val.raw_row[n] = (uint32) r;
			if (val.has_time)
			{
				const int64 t = sift_scope_scale_time(rb->i[sc->time_leaf][r], sc->time_unit);
				const uint8 tn = rb->isnull[sc->time_leaf][r];

				val.time[n] = t;
				val.time_null[n] = tn;
				if (!tn)
				{
					if (!has_t || t < val.time_min)
						val.time_min = t;
					if (!has_t || t > val.time_max)
						val.time_max = t;
					has_t = true;
				}
			}
			for (int q = 1; q < sc->nrings; q++)
			{
				const int	rl = sc->ring_leaf[q - 1];

				val.ring[q - 1][n] = sift_scope_scale_time(rb->i[rl][r], sc->ring_unit[q - 1]);
				val.ring_null[q - 1][n] = rb->isnull[rl][r];
			}
			for (int d = 0; d < sc->shape.ndims; d++)
				val.dim[d][n] = sift_f2s_dim_slab(p, rb, r, d);
			for (int m = 0; m < nbase; m++)
			{
				const int	leaf = sc->meas_leaf[m];

				if ((sc->shape.float_meas >> m) & 1)
					memcpy(&val.meas[m][n], &rb->f[leaf][r], sizeof(double));
				else
					val.meas[m][n] = rb->i[leaf][r];
				val.meas_null[m][n] = sift_f2s_slab_meas_null(rb, leaf, r);
			}
			n++;
		}
		if (sc->mem != NULL)
			sift_f2s_mem_release(sc->mem);
	}
	val.nrows = n;
	if (!has_t)
	{
		val.time_min = PG_INT64_MAX;
		val.time_max = PG_INT64_MIN;
	}
	sift_scope_slab_cache_put(key, p->snap, settled, settled_after, &val);
	if (val.member != NULL)
		pfree(val.member);
	if (val.tid != NULL)
		pfree(val.tid);
	if (val.raw_row != NULL)
		pfree(val.raw_row);
	if (val.time != NULL)
	{
		pfree(val.time);
		pfree(val.time_null);
	}
	for (int q = 1; q < sc->nrings; q++)
		if (val.ring[q - 1] != NULL)
		{
			pfree(val.ring[q - 1]);
			pfree(val.ring_null[q - 1]);
		}
	for (int d = 0; d < sc->shape.ndims; d++)
		if (val.dim[d] != NULL)
			pfree(val.dim[d]);
	for (int m = 0; m < nbase; m++)
		if (val.meas[m] != NULL)
		{
			pfree(val.meas[m]);
			pfree(val.meas_null[m]);
		}
}

static bool
append_cached_slab(struct SiftF2ScopeRowSet **a, SiftF2ScopeParts *p, const SiftPartitionEntry *e,
				   BlockNumber l0_head, const SiftSlabCacheEntry *c, uint64 *rows, uint64 max_rows)
{
	const SiftF2ScopeCfg *sc = p->sc;
	uint64		matched = 0;
	uint32		cidx;
	uint32		before;

	if (c->nrows == 0)
		return true;
	if (!p->added_span.all && c->has_time)
	{
		if (c->time_min <= c->time_max && !sift_scope_span_meets(&p->added_span, c->time_min, c->time_max))
			return true;
		for (uint32 i = 0; i < c->nrows; i++)
			if (!c->time_null[i] && sift_scope_span_has(&p->added_span, c->time[i], false))
				matched++;
		if (matched == 0)
			return true;
	}
	else
		matched = c->nrows;
	*rows += matched;
	if (*rows > max_rows)
		return false;
	if (*a == NULL)
		*a = sift_f2s_rowset_new(p, true);
	if ((*a)->cslabs == NULL)
		(*a)->cslabs = palloc(Max(p->mr.n, 1) * sizeof(SiftF2CachedSlabRef));
	cidx = (*a)->ncslabs;
	before = (*a)->n;
	sift_f2s_rowset_room(*a, (uint32) matched);
	for (uint32 i = 0; i < c->nrows; i++)
	{
		const uint32 k = (*a)->n;

		if (!p->added_span.all && c->has_time &&
			(c->time_null[i] || !sift_scope_span_has(&p->added_span, c->time[i], false)))
			continue;
		if ((*a)->only_keys != NULL && !sift_f2s_owns_any(p, c->member[i], p->fkeys, p->nfkeys))
			continue;
		(*a)->member[k] = c->member[i];
		(*a)->src[k] = SIFT_F2S_SRC_CACHED_SLAB | cidx;
		(*a)->g[k] = 0;
		(*a)->row[k] = c->raw_row[i];
		if ((*a)->tid != NULL)
			(*a)->tid[k] = c->tid[i];
		if ((*a)->time != NULL && c->time != NULL)
		{
			(*a)->time[k] = c->time[i];
			(*a)->time_null[k] = c->time_null[i];
		}
		for (int q = 1; q < sc->nrings; q++)
			if ((*a)->ring[q - 1] != NULL && q < c->nrings && c->ring[q - 1] != NULL)
			{
				(*a)->ring[q - 1][k] = c->ring[q - 1][i];
				(*a)->ring_null[q - 1][k] = c->ring_null[q - 1][i];
			}
		for (int d = 0; d < sc->shape.ndims; d++)
			if ((*a)->dim[d] != NULL && d < c->ndims && c->dim[d] != NULL)
				(*a)->dim[d][k] = c->dim[d][i];
		for (int m = 0; m < sc->shape.nmeas; m++)
			if ((*a)->meas[m] != NULL && m < c->nmeas && c->meas[m] != NULL)
			{
				(*a)->meas[m][k] = c->meas[m][i];
				(*a)->meas_null[m][k] = c->meas_null[m][i];
			}
		(*a)->n++;
	}
	if ((*a)->n > before)
		(*a)->cslabs[(*a)->ncslabs++] = (SiftF2CachedSlabRef) {
			.part_id = e->part_id,
			.slab_blk = l0_head,
			.is_href = c->is_href
		};
	return true;
}

bool
sift_f2s_added_slab_cached(struct SiftF2ScopeRowSet **a, SiftF2ScopeParts *p, const SiftPartitionEntry *e,
						   const SiftPartTailView *tv, const SiftPendDelIndex *px, MemoryContext cx, uint64 *rows, uint64 max_rows)
{
	const bool	can_cache = sift_f2s_snap_cacheable(p) && p->map_meas == 0 && p->list_meas == 0;
	const FullTransactionId snap_xmin = can_cache ? sift_vis_snap_xmin(p->snap) : InvalidFullTransactionId;
	SiftPartTailView local_tv;
	SiftSlabCacheKey key = {0};
	bool		settled = false;
	FullTransactionId settled_after = InvalidFullTransactionId;
	SiftRowBuf *rb;
	BlockNumber *pages;
	int			npages;
	uint32		before;
	uint64		matched = 0;

	if (tv == NULL)
	{
		sift_part_tail_read(p->rel, e, &local_tv);
		tv = &local_tv;
	}
	if (can_cache)
	{
		const SiftChainStamp st = sift_l0_slab_stamp(p->rel, e->part_id, tv->l0_head);
		const SiftChainStamp pd = tv->pd_head != InvalidBlockNumber ?
			sift_pend_del_stamp(p->rel, e->part_id, tv->pd_head, SIFT_PD_CHAIN_ALL) : (SiftChainStamp) {0};
		const bool	slab_settled = st.count == 0 ||
			(FullTransactionIdIsValid(st.max_xid) && FullTransactionIdIsValid(snap_xmin) &&
			 FullTransactionIdPrecedes(st.max_xid, snap_xmin));
		const bool	pd_settled = tv->pd_head == InvalidBlockNumber || pd.count == 0 ||
			(FullTransactionIdIsValid(pd.max_xid) && FullTransactionIdIsValid(snap_xmin) &&
			 FullTransactionIdPrecedes(pd.max_xid, snap_xmin));
		const SiftSlabCacheEntry *cached;
		SiftCachePin *pin;

		key = (SiftSlabCacheKey) {
			.locator = p->rel->rd_locator,
			.relhash = sift_f2_rel_hash(p->rel),
			.has_relhash = true,
			.part_id = e->part_id,
			.slab_blk = tv->l0_head,
			.slab_lsn = st.lsn,
			.slab_count = st.count,
			.slab_pages = st.pages,
			.pend_del_blk = tv->pd_head,
			.pd_lsn = pd.lsn,
			.pd_count = pd.count,
			.pd_pages = pd.pages,
			.ord = p->sc->ord,
			.summary = p->sc->summary,
			.meta_gen = p->pair_gen,
			.excl_leaf = p->excl_leaf
		};
		settled = slab_settled && pd_settled;
		if (settled)
			settled_after = max_fxid(st.count > 0 ? st.max_xid : InvalidFullTransactionId,
									 pd.count > 0 ? pd.max_xid : InvalidFullTransactionId);
		if ((cached = sift_scope_slab_cache_get(&key, p->snap, snap_xmin, &pin)) != NULL)
		{
			const bool	covers = slab_exact_covers(cached->exact, query_exact_need(p));
			const bool	ok = !covers || append_cached_slab(a, p, e, tv->l0_head, cached, rows, max_rows);

			sift_pin_cache_unpin(pin);
			if (covers)
				return ok;
		}
	}
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	rb = sift_rowbuf_new(&p->store->spec);
	sift_l0_slab_read(p->rel, e->part_id, tv->l0_head, rb, &p->store->spec, p->snap, &pages, &npages);
	if (can_cache)
		cache_slab_entry(p, e, tv->l0_head, px, rb, &key, settled, settled_after);
	if (!p->added_span.all && p->sc->time_leaf >= 0)
	{
		for (int r = 0; r < rb->n; r++)
			if (slab_row_in_span(p, rb, r))
				matched++;
		if (matched == 0)
		{
			sift_rowbuf_free(rb);
			return true;
		}
	}
	else
		matched = rb->n;
	*rows += matched;
	if (*rows > max_rows || !slab_exact_covers(slab_exact(p, rb, query_exact_need(p), &p->added_span), query_exact_need(p)) ||
		(p->need_complete_maps && !sift_f2s_maps_slab_complete(p, rb, &p->added_span)))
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
		*a = sift_f2s_rowset_new(p, true);
	if ((*a)->bufs == NULL)
		(*a)->bufs = palloc(Max(p->mr.n, 1) * sizeof(SiftRowBuf *));
	before = (*a)->n;
	sift_f2s_added_slab_rows(*a, p, rb, px, (*a)->nbufs);
	if ((*a)->n == before)
	{
		sift_rowbuf_free(rb);
		return true;
	}
	MemoryContextSetParent(rb->cx, cx);
	(*a)->bufs[(*a)->nbufs++] = rb;
	return true;
}

static void
copy_rowbuf_cells(const SiftRowBuf *rb, int r, const int *leaves, int nleaves, SiftF2ScopeCell *cells, MemoryContext out)
{
	MemoryContext old = MemoryContextSwitchTo(out);

	for (int j = 0; j < nleaves; j++)
	{
		const SiftCell c = sift_rowbuf_cell(rb, leaves[j], r);
		char	   *copy = c.s != NULL && !c.isnull ? memcpy(palloc(c.slen + 1), c.s, c.slen) : NULL;

		if (copy != NULL)
			copy[c.slen] = '\0';
		cells[j] = (SiftF2ScopeCell) {.i = c.i,.f = c.f,.s = copy,.len = c.slen,.isnull = c.isnull,.tag = c.tag};
	}
	MemoryContextSwitchTo(old);
}

void
sift_f2s_cached_slab_cells(SiftF2ScopeParts *p, const SiftF2CachedSlabRef *ref, const SiftF2ScopeAdded *const *order,
						   int count, const SiftF2ScopeAdded *base, const int *leaves, int nleaves,
						   SiftF2ScopeCell *cells, MemoryContext out)
{
	const struct SiftF2ScopeRowSet *a = p->added;
	/* check-memory: allow bounded to one micro-slab or Top-K limit */
	SiftRowBuf *rb = sift_rowbuf_new(&p->store->spec);

	if (ref->is_href)
	{
		SiftL0HeapRef *refs = palloc0(Max(count, 1) * sizeof(*refs));

		for (int q = 0; q < count; q++)
		{
			const uint64 tid = a->tid[order[q]->row];

			sift_f2_tid_set(&refs[q].ctid, tid);
			refs[q].xmin = InvalidTransactionId;
		}
		sift_href_rows(p->rel, p->snap, NULL, refs, (uint32) count, rb);
		pfree(refs);
		for (int q = 0; q < count; q++)
		{
			const uint64 want = a->tid[order[q]->row];
			int			at = -1;

			for (int r = 0; r < rb->n; r++)
				if (rb->tid[r] == want)
				{
					at = r;
					break;
				}
			SIFT_INVARIANT(at >= 0, "scope cached slab: winning Top-K row tid %llu not found in heap", (unsigned long long) want);
			copy_rowbuf_cells(rb, at, leaves, nleaves, cells + (order[q] - base) * nleaves, out);
		}
	}
	else
	{
		sift_l0_slab_read(p->rel, ref->part_id, ref->slab_blk, rb, &p->store->spec, p->snap, NULL, NULL);
		for (int q = 0; q < count; q++)
		{
			const uint32 raw_r = a->row[order[q]->row];

			SIFT_INVARIANT(raw_r < (uint32) rb->n, "scope cached slab: row %u out of range %d", raw_r, rb->n);
			copy_rowbuf_cells(rb, (int) raw_r, leaves, nleaves, cells + (order[q] - base) * nleaves, out);
		}
	}
	sift_rowbuf_free(rb);
}

/* ---- 2. MVCC-safe per-dirty-part DV mini-delta cache ---- */

static void
fold_dv_entry(SiftF2ScopeParts *p, const SiftDvDeltaEntry *e, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k)
{
	SiftScopeRows rows = {0};

	if (e->nrows == 0)
		return;
	rows.n = e->nrows;
	rows.dset_filter_meas_p1 = p->sc->shape.ndsets >= 2 && p->sc->dset_filter_meas >= 0 &&
		(((p->need.meas_mask | p->need.map_mask) >> p->sc->dset_filter_meas) & 1) ? (uint8) (p->sc->dset_filter_meas + 1) : 0;
	rows.member = e->member;
	rows.time = e->time;
	rows.time_null = e->time_null;
	for (uint16 d = 0; d < e->ndims; d++)
		rows.dim[d] = e->dim[d];
	for (uint16 m = 0; m < e->nmeas; m++)
	{
		rows.meas[m] = e->meas[m];
		rows.meas_null[m] = e->meas_null[m];
	}
	for (uint32 i = 0; i < e->nrows; i++)
	{
		if (!sift_f2s_owns(p, e->member[i], scope_key))
			continue;
		if (!span.all && (e->time == NULL || !sift_scope_span_has(&span, e->time[i], e->time_null[i])))
			continue;
		sift_f2s_sink_add(k, &rows, i, e->time != NULL ? e->time[i] : 0);
	}
}

static bool
build_part_dv_entry(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftScopeNeedMask decode_need, SiftDvDeltaEntry *out)
{
	const SiftF2ScopeCfg *sc = p->sc;
	const SiftDv *dv;
	uint32		total = 0;
	uint32		n = 0;
	SiftPartReadPage *page;

	(void) sift_f2s_slot_dv(p, s, 0);
	dv = s->dv;
	*out = (SiftDvDeltaEntry) {
		.nmeas = sc->shape.nmeas,
		.ndims = sc->shape.ndims,
		.has_time = sc->time_leaf >= 0
	};
	if (dv == NULL || dv->ndirty == 0)
		return true;
	for (int d = 0; d < dv->ndirty; d++)
	{
		const uint16 *rows;
		const uint32 ng = sift_f2s_granule_gone(p, s, dv->gran[d].granule_id, &rows);

		total += ng;
		if (total > SIFT_DV_PART_CACHE_MAX_ROWS)
			return false;
	}
	if (total == 0)
		return true;
	out->member = palloc((Size) total * sizeof(int64));
	if (out->has_time)
	{
		out->time = palloc((Size) total * sizeof(int64));
		out->time_null = palloc(total);
	}
	for (int d = 0; d < sc->shape.ndims; d++)
		if ((decode_need.dim_mask >> d) & 1)
			out->dim[d] = palloc((Size) total * sizeof(int64));
	for (int m = 0; m < sc->shape.nmeas; m++)
		if (((decode_need.meas_mask | decode_need.map_mask) >> m) & 1)
		{
			out->meas[m] = palloc((Size) total * sizeof(int64));
			out->meas_null[m] = palloc(total);
		}
	SiftPart   *part = sift_f2s_slot_part(p, s);
	SiftPartReadPage *saved_page = part->read_page;

	page = palloc0(sizeof(*page));
	part->read_page = page;
	PG_TRY();
	{
		for (int d = 0; d < dv->ndirty; d++)
		{
			const uint32 g = dv->gran[d].granule_id;
			const uint16 *rows;
			const uint32 ng = sift_f2s_granule_gone(p, s, g, &rows);
			SiftScopeRows r = {0};
			MemoryContext old;

			if (ng == 0)
				continue;
			old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));
			r.want_filter = p->meta_excl_covered;
			r.has_need = true;
			r.need = decode_need;
			sift_f2s_decode_rows(p, s, g, rows, ng, false, &r);
			MemoryContextSwitchTo(old);
			for (uint32 i = 0; i < ng; i++)
			{
				if ((r.excluded != NULL && r.excluded[i]) || r.member_null[i])
					continue;
				out->member[n] = r.member[i];
				if (out->has_time)
				{
					out->time[n] = r.time[i];
					out->time_null[n] = r.time_null[i];
				}
				for (int k = 0; k < sc->shape.ndims; k++)
					if (out->dim[k] != NULL && r.dim[k] != NULL)
						out->dim[k][n] = r.dim[k][i];
				for (int m = 0; m < sc->shape.nmeas; m++)
					if (out->meas[m] != NULL && r.meas[m] != NULL)
					{
						out->meas[m][n] = r.meas[m][i];
						out->meas_null[m][n] = r.meas_null[m][i];
					}
				n++;
			}
		}
	}
	PG_FINALLY();
	{
		part->read_page = saved_page;
	}
	PG_END_TRY();
	pfree(page);
	out->nrows = n;
	return true;
}

static void
free_dv_entry(SiftDvDeltaEntry *e)
{
	if (e->member != NULL)
		pfree(e->member);
	if (e->time != NULL)
	{
		pfree(e->time);
		pfree(e->time_null);
	}
	for (uint16 d = 0; d < e->ndims; d++)
		if (e->dim[d] != NULL)
			pfree(e->dim[d]);
	for (uint16 m = 0; m < e->nmeas; m++)
		if (e->meas[m] != NULL)
		{
			pfree(e->meas[m]);
			pfree(e->meas_null[m]);
		}
}

/* The rows of the dirty parts' delete deltas the key owns in span, into k; false when a part keeps none (the caller reads the gone rows instead) */
bool
sift_f2s_dv_delta_sink(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k)
{
	const FullTransactionId snap_xmin = sift_vis_snap_xmin(p->snap);
	SiftScopeReadMask mask = {0};
	const int	excl_key = p->meta_excl_covered ? p->excl_leaf : -1;
	const int	nbase = sift_f2s_base_measures(p->sc);
	const uint32 base_mask = nbase >= 32 ? UINT32_MAX : (UINT32_C(1) << nbase) - 1;
	const uint32 plain_mask = base_mask & ~p->sc->path_meas;
	const uint32 all_dims = p->sc->shape.ndims >= 32 ? UINT32_MAX : (UINT32_C(1) << p->sc->shape.ndims) - 1;
	const SiftScopeNeedMask decode_need = {
		.meas_mask = plain_mask | p->need.meas_mask,
		.dim_mask = all_dims | p->need.dim_mask,
		.map_mask = p->need.map_mask,
		.distinct = true
	};

	if (p->need_summary_excl || !sift_f2s_snap_cacheable(p))
		return false;
	if (p->meta != NULL)
		sift_f2s_read_mask(p, p->meta, &scope_key, 1, p->changed, p->nchanged, &span, &mask);
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];

		if (s->part_gen == 0 || !sift_rmask_want_span(&mask, s->base, s->ng) || !sift_f2s_slot_dirty(p, s))
			continue;
		if (s->unseen || s->d.dv_blk == InvalidBlockNumber)
		{
			SIFT_XS_WHY(bypass, s->unseen ? "unsettled_xid" : "no_dv");
			if (mask.want != NULL)
				pfree(mask.want);
			return false;
		}
	}
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		SiftChainStamp st;
		SiftDvDeltaKey key;
		const SiftDvDeltaEntry *cached;
		SiftCachePin *pin;

		if (s->part_gen == 0 || !sift_rmask_want_span(&mask, s->base, s->ng) || !sift_f2s_slot_dirty(p, s))
			continue;
		if (!span.all && (s->d.section_flags & SIFT_PART_DESC_DV_META) &&
			(s->d.dv_nrows == 0 || !sift_scope_span_meets(&span, s->d.dv_time_min, s->d.dv_time_max)))
			continue;
		st = slot_dv_stamp(p, s);
		key = (SiftDvDeltaKey) {
			.locator = p->rel->rd_locator,
			.relhash = sift_f2_rel_hash(p->rel),
			.has_relhash = true,
			.part_gen = s->part_gen,
			.dv_gen = s->d.dv_gen,
			.dv_lsn = st.lsn,
			.dv_count = st.count,
			.dv_pages = st.pages,
			.ord = p->sc->ord,
			.summary = p->sc->summary,
			.meta_gen = p->pair_gen,
			.excl_key = excl_key,
			.need = decode_need
		};
		if ((cached = sift_scope_dv_delta_get(&key, p->snap, snap_xmin, &pin)) != NULL)
		{
			fold_dv_entry(p, cached, scope_key, span, k);
			sift_pin_cache_unpin(pin);
			continue;
		}
		{
			SiftDvDeltaEntry built;
			const bool	ins_ok = sift_vis_part_inserts_settled(&s->d, snap_xmin);
			const bool	dv_ok = FullTransactionIdIsValid(snap_xmin) &&
				(!FullTransactionIdIsValid(st.max_xid) || FullTransactionIdPrecedes(st.max_xid, snap_xmin));
			const bool	settled = ins_ok && dv_ok;
			const FullTransactionId settled_after = settled ? max_fxid(s->d.max_xid, st.max_xid) : InvalidFullTransactionId;

			if (!build_part_dv_entry(p, s, decode_need, &built))
			{
				free_dv_entry(&built);
				if (mask.want != NULL)
					pfree(mask.want);
				return false;
			}
			key.need = decode_need;
			sift_scope_dv_delta_put(&key, p->snap, settled, settled_after, &built);
			fold_dv_entry(p, &built, scope_key, span, k);
			free_dv_entry(&built);
		}
	}
	if (mask.want != NULL)
		pfree(mask.want);
	return true;
}

/* ---- 3. MVCC-safe rebuilt object-live cube cache ---- */

static bool
ensure_live_sig(SiftF2ScopeParts *p)
{
	const FullTransactionId snap_xmin = sift_vis_snap_xmin(p->snap);
	uint64		sig = UINT64_C(0x517cc1b727220a95);
	bool		all_settled = FullTransactionIdIsValid(snap_xmin);
	FullTransactionId settled_after = InvalidFullTransactionId;

	if (p->nchanged != 0 || p->need_summary_excl)
		SIFT_XS_WHY(bypass, p->nchanged != 0 ? "changed_pairs" : "null_filter");
	if (!p->any_dirty || p->pair_gen == 0 || p->nchanged != 0 || p->need_summary_excl || !sift_f2s_snap_cacheable(p))
		return false;
	if (p->live_sig_ready)
		return p->live_dv_sig != 0;
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		SiftChainStamp st;

		if (s->part_gen == 0 || !sift_f2s_slot_dirty(p, s))
			continue;
		if (s->unseen || s->d.dv_blk == InvalidBlockNumber)
		{
			SIFT_XS_WHY(bypass, s->unseen ? "unsettled_xid" : "no_dv");
			p->live_sig_ready = true;
			p->live_dv_sig = 0;
			return false;
		}
		st = slot_dv_stamp(p, s);
		sig = mix64(sig, s->part_gen);
		sig = mix64(sig, s->d.dv_gen);
		sig = mix64(sig, st.lsn);
		sig = mix64(sig, st.count);
		sig = mix64(sig, st.pages);
		all_settled &= sift_vis_part_inserts_settled(&s->d, snap_xmin) &&
			(!FullTransactionIdIsValid(st.max_xid) || FullTransactionIdPrecedes(st.max_xid, snap_xmin));
		if (all_settled)
			settled_after = max_fxid(settled_after, max_fxid(s->d.max_xid, st.max_xid));
	}
	p->live_dv_sig = sig == 0 ? 1 : sig;
	p->live_all_settled = all_settled;
	p->live_settled_after = all_settled ? settled_after : InvalidFullTransactionId;
	p->live_sig_ready = true;
	return true;
}

bool
sift_f2s_live_cube_lookup(SiftF2ScopeParts *p, int64 scope_key, int32 month, bool unfiltered_excl, bool distinct, SiftScopeCubeAcc *out, bool *have)
{
	SiftLiveCubeKey key;
	bool		is_empty = false;

	if (!ensure_live_sig(p))
		return false;
	key = (SiftLiveCubeKey) {
		.locator = p->rel->rd_locator,
		.relhash = sift_f2_rel_hash(p->rel),
		.has_relhash = true,
		.meta_gen = p->pair_gen,
		.dv_sig = p->live_dv_sig,
		.summary = p->sc->summary,
		.ord = p->sc->ord,
		.excl_leaf = p->excl_leaf,
		.unfiltered_excl = unfiltered_excl,
		.distinct = distinct,
		.scope_key = scope_key,
		.month_id = month,
		.need = p->need
	};
	if (!sift_scope_live_cube_get(&key, p->snap, sift_vis_snap_xmin(p->snap), out, &is_empty))
		return false;
	*have = !is_empty;
	return true;
}

void
sift_f2s_live_cube_store(SiftF2ScopeParts *p, int64 scope_key, int32 month, bool unfiltered_excl, bool distinct, const SiftScopeCubeAcc *cube)
{
	SiftLiveCubeKey key;

	if (!ensure_live_sig(p))
		return;
	key = (SiftLiveCubeKey) {
		.locator = p->rel->rd_locator,
		.relhash = sift_f2_rel_hash(p->rel),
		.has_relhash = true,
		.meta_gen = p->pair_gen,
		.dv_sig = p->live_dv_sig,
		.summary = p->sc->summary,
		.ord = p->sc->ord,
		.excl_leaf = p->excl_leaf,
		.unfiltered_excl = unfiltered_excl,
		.distinct = distinct,
		.scope_key = scope_key,
		.month_id = month,
		.need = p->need
	};
	sift_scope_live_cube_put(&key, p->snap, p->live_all_settled, p->live_settled_after, cube);
}
