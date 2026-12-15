/*
 * col/f2/tier/prefetch.c - survivor-driven async multi-range planner and persistent-multi prefetch pipeline
 * for remote tiered parts (col/f2/tier/prefetch.h).
 */
#include "core/host.h"

#include "miscadmin.h"
#include "utils/memutils.h"

#include "col/f2/part/pin_scan.h"
#include "col/f2/tier/host.h"
#include "col/f2/tier/prefetch.h"
#include "core/memtrack.h"

typedef struct PfBuf
{
	struct PfBuf *next;
	uint64		stream_off;
	uint64		len;
	char	   *data;
} PfBuf;

typedef struct PfSlot
{
	bool		active;
	SiftTierAsyncReq *req;
	uint64		stream_off;
	uint64		len;
	uint32		first_range;
	uint32		last_range;
	char	   *buf;
} PfSlot;

typedef struct PfQueued
{
	uint64		stream_off;
	uint64		len;
	uint32		first_range;
	uint32		last_range;
} PfQueued;

struct SiftTierPrefetch
{
	MemoryContext cx;
	SiftTierVia via;
	SiftTierRemote *remote;
	PfSlot		slots[SIFT_TIER_PF_MAX_CONCURRENT];
	int			ninflight;
	uint64		inflight_bytes;
	PfQueued   *queue;
	int			qhead;
	int			qtail;
	int			qcap;
	PfBuf	   *ready;
	uint64		ready_bytes;
	uint64		cursor_off;
	bool		has_err;
	uint64		err_off;
	uint64		err_len;
	SiftTierStatus err_status;
	SiftTierErr err_detail;
};

static inline uint64
pf_stream_base(const SiftTierRemote *r)
{
	return (r->ref.flags & SIFT_TIER_OBJ_V2) != 0 ? 0 : sizeof(SiftRemotePartHeader) + r->hdr.header_len;
}

static int
raw_range_cmp(const void *av, const void *bv)
{
	const SiftTierRawRange *a = av;
	const SiftTierRawRange *b = bv;

	if (a->off != b->off)
		return a->off < b->off ? -1 : 1;
	if (a->len != b->len)
		return a->len < b->len ? -1 : 1;
	return 0;
}

static void
plan_push(SiftTierPlanRange **out, int *n, int *cap, SiftTierPlanRange item)
{
	if (*n == *cap)
	{
		int			next_cap = *cap > 0 ? *cap * 2 : 16;

		*out = *out != NULL ? repalloc(*out, sizeof(SiftTierPlanRange) * next_cap) : palloc(sizeof(SiftTierPlanRange) * next_cap);
		*cap = next_cap;
	}
	(*out)[(*n)++] = item;
}

int
sift_tier_plan_ranges(const SiftTierRawRange *in, int nin, SiftTierPlanRange **out)
{
	SiftTierRawRange *sorted;
	int			ns = 0;
	int			nd = 0;
	SiftTierPlanRange *plan = NULL;
	int			nplan = 0;
	int			cap = 0;

	*out = NULL;
	if (nin <= 0)
		return 0;
	sorted = palloc(sizeof(SiftTierRawRange) * nin);
	for (int i = 0; i < nin; i++)
		if (in[i].len > 0)
			sorted[ns++] = in[i];
	if (ns == 0)
	{
		pfree(sorted);
		return 0;
	}
	if (ns > 1)
		qsort(sorted, ns, sizeof(SiftTierRawRange), raw_range_cmp);
	/* Merge overlapping or contiguous raw ranges first */
	for (int i = 0; i < ns; i++)
	{
		if (nd > 0 && sorted[i].off <= sorted[nd - 1].off + sorted[nd - 1].len)
		{
			uint64		end = Max(sorted[nd - 1].off + sorted[nd - 1].len, sorted[i].off + sorted[i].len);

			sorted[nd - 1].len = end - sorted[nd - 1].off;
		}
		else
			sorted[nd++] = sorted[i];
	}
	for (int i = 0; i < nd; i++)
	{
		uint64		off = sorted[i].off;
		uint64		rem = sorted[i].len;

		while (rem > 0)
		{
			uint64		piece = Min(rem, SIFT_TIER_PF_MAX_GET_BYTES);

			if (nplan > 0)
			{
				SiftTierPlanRange *cur = &plan[nplan - 1];
				uint64		gap = off - (cur->off + cur->len);
				uint64		new_len = (off + piece) - cur->off;
				uint64		new_useful = cur->useful_bytes + piece;
				uint64		new_gap = cur->gap_bytes + gap;

				if (gap <= SIFT_TIER_PF_MAX_GAP_BYTES &&
					new_len <= SIFT_TIER_PF_MAX_GET_BYTES &&
					new_gap <= new_useful / SIFT_TIER_PF_OVERFETCH_DEN)
				{
					cur->len = new_len;
					cur->useful_bytes = new_useful;
					cur->gap_bytes = new_gap;
					off += piece;
					rem -= piece;
					continue;
				}
			}
			plan_push(&plan, &nplan, &cap, (SiftTierPlanRange) {
				.off = off,
				.len = piece,
				.useful_bytes = piece,
				.gap_bytes = 0
			});
			off += piece;
			rem -= piece;
		}
	}
	pfree(sorted);
	*out = plan;
	return nplan;
}

static void
pf_evict_behind(SiftTierPrefetch *pf, uint64 min_off)
{
	PfBuf	  **pp = &pf->ready;

	while (*pp != NULL)
	{
		PfBuf	   *b = *pp;

		if (b->stream_off + b->len <= min_off)
		{
			*pp = b->next;
			pf->ready_bytes -= b->len;
			pfree(b->data);
			pfree(b);
		}
		else
			pp = &b->next;
	}
}

static bool
pf_range_covered(const SiftTierPrefetch *pf, uint64 off, uint64 len)
{
	uint64		end = off + len;

	for (const PfBuf *b = pf->ready; b != NULL; b = b->next)
		if (b->stream_off <= off && b->stream_off + b->len >= end)
			return true;
	for (int i = 0; i < SIFT_TIER_PF_MAX_CONCURRENT; i++)
		if (pf->slots[i].active && pf->slots[i].stream_off <= off && pf->slots[i].stream_off + pf->slots[i].len >= end)
			return true;
	for (int i = pf->qhead; i < pf->qtail; i++)
		if (pf->queue[i].stream_off <= off && pf->queue[i].stream_off + pf->queue[i].len >= end)
			return true;
	if (pf->via.cache != NULL &&
		sift_tier_cache_has_range(pf->via.cache, &pf->remote->ref, pf_stream_base(pf->remote) + off, len))
		return true;
	return false;
}

static void
pf_record_err(SiftTierPrefetch *pf, uint64 off, uint64 len, SiftTierStatus st, const SiftTierErr *err)
{
	if (!pf->has_err)
	{
		pf->has_err = true;
		pf->err_off = off;
		pf->err_len = len;
		pf->err_status = st;
		pf->err_detail = *err;
	}
}

static void
pf_dispatch(SiftTierPrefetch *pf)
{
	SiftTierBackend *be = pf->via.be;
	SiftTierRemote *r = pf->remote;
	uint64		base = pf_stream_base(r);

	while (pf->qhead < pf->qtail && pf->ninflight < SIFT_TIER_PF_MAX_CONCURRENT)
	{
		PfQueued   *q = &pf->queue[pf->qhead];
		PfSlot	   *slot = NULL;
		SiftTierRangeGet get;
		SiftTierErr err = {0};
		SiftTierStatus st;

		if (pf->inflight_bytes + q->len > SIFT_TIER_PF_MAX_OUTSTANDING)
			break;
		for (int i = 0; i < SIFT_TIER_PF_MAX_CONCURRENT; i++)
			if (!pf->slots[i].active)
			{
				slot = &pf->slots[i];
				break;
			}
		if (slot == NULL)
			break;
		slot->buf = MemoryContextAlloc(pf->cx, q->len);
		slot->stream_off = q->stream_off;
		slot->len = q->len;
		slot->first_range = q->first_range;
		slot->last_range = q->last_range;
		get = (SiftTierRangeGet) {
			.key = r->key,
			.off = base + q->stream_off,
			.len = q->len,
			.dst = slot->buf
		};
		st = be->ops->async_submit(be, pf, &get, slot, &slot->req, &err);
		if (st != SIFT_TIER_OK)
		{
			pfree(slot->buf);
			slot->buf = NULL;
			slot->req = NULL;
			pf_record_err(pf, q->stream_off, q->len, st, &err);
			pf->qhead++;
			break;
		}
		slot->active = true;
		pf->ninflight++;
		pf->inflight_bytes += q->len;
		pf->qhead++;
	}
	if (pf->qhead == pf->qtail)
		pf->qhead = pf->qtail = 0;
}

static void
pf_verify_and_publish(SiftTierPrefetch *pf, PfSlot *slot, SiftTierStatus st, const SiftTierErr *err)
{
	SiftTierRemote *r = pf->remote;

	slot->active = false;
	slot->req = NULL;
	pf->ninflight--;
	pf->inflight_bytes -= slot->len;
	if (st != SIFT_TIER_OK)
	{
		pfree(slot->buf);
		slot->buf = NULL;
		pf_record_err(pf, slot->stream_off, slot->len, st, err);
		return;
	}
	for (uint32 j = slot->first_range; j <= slot->last_range && j < r->hdr.nranges; j++)
	{
		const SiftRemoteRange *g = &r->ranges[j];

		if (g->off < slot->stream_off || g->off + g->len > slot->stream_off + slot->len)
			continue;
		if (sift_tier_crc32c_extend(0, slot->buf + (g->off - slot->stream_off), g->len) != g->crc32c)
		{
			SiftTierErr cerr = {0};

			pfree(slot->buf);
			slot->buf = NULL;
			sift_tier_fail(&cerr, SIFT_TIER_E_CORRUPT, "range %u of object %s has the wrong checksum", j, r->key);
			pf_record_err(pf, slot->stream_off, slot->len, SIFT_TIER_E_CORRUPT, &cerr);
			return;
		}
	}
	for (uint32 j = slot->first_range; j <= slot->last_range && j < r->hdr.nranges; j++)
	{
		const SiftRemoteRange *g = &r->ranges[j];

		if (r->verified_gen != NULL && g->off >= slot->stream_off && g->off + g->len <= slot->stream_off + slot->len)
			r->verified_gen[j] = sift_tier_cache_slot_gen(pf->via.cache, &r->ref, pf_stream_base(r) + g->off, g->len);
	}
	{
		PfBuf	   *b = MemoryContextAlloc(pf->cx, sizeof(*b));

		b->stream_off = slot->stream_off;
		b->len = slot->len;
		b->data = slot->buf;
		b->next = pf->ready;
		pf->ready = b;
		pf->ready_bytes += b->len;
		slot->buf = NULL;
	}
}

static void
pf_poll(SiftTierPrefetch *pf, int wait_ms)
{
	SiftTierBackend *be = pf->via.be;
	SiftTierAsyncDone done;
	SiftTierErr err = {0};
	int			inflight = 0;

	if (pf->ninflight > 0)
		(void) be->ops->async_step(be, pf, wait_ms, &inflight, &err);
	while (be->ops->async_pop(be, pf, &done))
		pf_verify_and_publish(pf, (PfSlot *) done.ud, done.status, &done.err);
	pf_dispatch(pf);
}

SiftTierPrefetch *
sift_tier_pf_open(const SiftTierVia *via, SiftTierRemote *r)
{
	MemoryContext cx;
	SiftTierPrefetch *pf;

	if (via == NULL || via->be == NULL || via->be->ops->async_submit == NULL || r == NULL ||
		r->pf != NULL || r->index_levels > 0 || r->ranges == NULL)
		return NULL;
	cx = sift_mem_allocset_create(GetMemoryChunkContext(r), "sift tier prefetch");
	pf = MemoryContextAllocZero(cx, sizeof(*pf));
	pf->cx = cx;
	pf->via = *via;
	pf->remote = r;
	r->pf = pf;
	return pf;
}

void
sift_tier_pf_close(SiftTierPrefetch *pf)
{
	SiftTierBackend *be;

	if (pf == NULL)
		return;
	be = pf->via.be;
	if (pf->remote != NULL && pf->remote->pf == pf)
		pf->remote->pf = NULL;
	for (int i = 0; i < SIFT_TIER_PF_MAX_CONCURRENT; i++)
	{
		if (pf->slots[i].active && pf->slots[i].req != NULL)
		{
			be->ops->async_cancel(be, pf->slots[i].req);
			pf->slots[i].active = false;
			pf->slots[i].req = NULL;
		}
	}
	MemoryContextDelete(pf->cx);
}

void
sift_tier_pf_enqueue(SiftTierPrefetch *pf, const SiftTierRawRange *raw, int nraw)
{
	SiftTierRemote *r;
	SiftTierRawRange *desired = NULL;
	int			ndesired = 0;
	int			dcap = 0;
	SiftTierPlanRange *planned = NULL;
	int			nplanned;

	if (pf == NULL || nraw <= 0)
		return;
	r = pf->remote;
	pf_poll(pf, 0);
	for (int i = 0; i < nraw; i++)
	{
		uint32		first = 0;
		uint32		nr;

		if (raw[i].len == 0 || raw[i].off + raw[i].len > r->hdr.stream_len)
			continue;
		nr = sift_tier_ranges_cover(r->ranges, r->hdr.nranges, raw[i].off, raw[i].len, &first);
		for (uint32 j = first; j < first + nr; j++)
		{
			const SiftRemoteRange *g = &r->ranges[j];

			if (pf_range_covered(pf, g->off, g->len))
				continue;
			if (ndesired == dcap)
			{
				int			next_cap = dcap > 0 ? dcap * 2 : 32;

				desired = desired != NULL ? repalloc(desired, sizeof(*desired) * next_cap) : palloc(sizeof(*desired) * next_cap);
				dcap = next_cap;
			}
			desired[ndesired++] = (SiftTierRawRange) {.off = g->off,.len = g->len};
		}
	}
	if (ndesired == 0)
		return;
	nplanned = sift_tier_plan_ranges(desired, ndesired, &planned);
	pfree(desired);
	for (int i = 0; i < nplanned; i++)
	{
		uint32		first = 0;
		uint32		nr;
		MemoryContext old;

		if (pf_range_covered(pf, planned[i].off, planned[i].len))
			continue;
		nr = sift_tier_ranges_cover(r->ranges, r->hdr.nranges, planned[i].off, planned[i].len, &first);
		if (nr == 0)
			continue;
		old = MemoryContextSwitchTo(pf->cx);
		if (pf->qtail == pf->qcap)
		{
			int			next_cap = pf->qcap > 0 ? pf->qcap * 2 : 32;

			pf->queue = pf->queue != NULL ? repalloc(pf->queue, sizeof(PfQueued) * next_cap) : palloc(sizeof(PfQueued) * next_cap);
			pf->qcap = next_cap;
		}
		pf->queue[pf->qtail++] = (PfQueued) {
			.stream_off = planned[i].off,
			.len = planned[i].len,
			.first_range = first,
			.last_range = first + nr - 1
		};
		MemoryContextSwitchTo(old);
	}
	if (planned != NULL)
		pfree(planned);
	pf_dispatch(pf);
}

void
sift_tier_pf_advance(SiftTierPrefetch *pf, uint64 cursor_off)
{
	if (pf == NULL)
		return;
	if (cursor_off > pf->cursor_off)
	{
		pf->cursor_off = cursor_off;
		pf_evict_behind(pf, cursor_off);
	}
	pf_poll(pf, 0);
}

static bool
pf_pending_covers(const SiftTierPrefetch *pf, uint64 at)
{
	for (int i = 0; i < SIFT_TIER_PF_MAX_CONCURRENT; i++)
		if (pf->slots[i].active && pf->slots[i].stream_off <= at && at < pf->slots[i].stream_off + pf->slots[i].len)
			return true;
	for (int i = pf->qhead; i < pf->qtail; i++)
		if (pf->queue[i].stream_off <= at && at < pf->queue[i].stream_off + pf->queue[i].len)
			return true;
	return false;
}

SiftTierStatus
sift_tier_pf_read(SiftTierPrefetch *pf, uint64 off, uint64 len, void *dst, bool *handled, SiftTierErr *err)
{
	uint64		at = off;
	uint64		end = off + len;

	*handled = false;
	if (pf == NULL || len == 0)
		return SIFT_TIER_OK;
	pf_poll(pf, 0);
	while (at < end)
	{
		const PfBuf *found = NULL;

		for (const PfBuf *b = pf->ready; b != NULL; b = b->next)
		{
			if (b->stream_off <= at && at < b->stream_off + b->len)
			{
				found = b;
				break;
			}
		}
		if (found != NULL)
		{
			uint64		take = Min(end - at, found->stream_off + found->len - at);

			memcpy((char *) dst + (at - off), found->data + (at - found->stream_off), take);
			at += take;
			continue;
		}
		if (pf->has_err && pf->err_off < end && pf->err_off + pf->err_len > at)
		{
			*handled = true;
			*err = pf->err_detail;
			return pf->err_status;
		}
		if (!pf_pending_covers(pf, at))
			return SIFT_TIER_OK;
		CHECK_FOR_INTERRUPTS();
		pf_dispatch(pf);
		pf_poll(pf, 50);
	}
	*handled = true;
	return SIFT_TIER_OK;
}

typedef struct PfSlotCb
{
	MemoryContextCallback cb;
	SiftTierPrefetch **slot;
} PfSlotCb;

static void
pf_slot_cb_cleanup(void *arg)
{
	PfSlotCb   *c = arg;

	if (*c->slot != NULL)
	{
		sift_tier_pf_close(*c->slot);
		*c->slot = NULL;
	}
}

void
sift_tier_pf_table_step(Relation rel, SiftF2PartPin *pin, uint32 g, MemoryContext owner_cx,
						SiftTierPrefetch **pf_slot, uint32 *next_g, bool *cb_armed,
						bool (*wanted) (void *arg, uint32 g), void *wanted_arg)
{
	const SiftPart *part;
	const SiftSecDirEntry *gs;
	const SiftGranuleDesc *dir;

	if (pin == NULL || pin->part == NULL || pin->part->remote == NULL || pin->gdir == NULL)
		return;
	part = pin->part;
	gs = sift_part_section(part, SEC_GRANULES);
	dir = pin->gdir;
	if (gs == NULL || g >= part->hdr.ngranules)
		return;
	if (!*cb_armed)
	{
		PfSlotCb   *c = MemoryContextAllocZero(owner_cx, sizeof(*c));

		c->cb.func = pf_slot_cb_cleanup;
		c->cb.arg = c;
		c->slot = pf_slot;
		MemoryContextRegisterResetCallback(owner_cx, &c->cb);
		*cb_armed = true;
	}
	if (*pf_slot == NULL)
		*pf_slot = sift_tier_host_pf_open(rel, part->remote);
	if (*pf_slot == NULL)
		return;
	if (g >= *next_g)
	{
		SiftTierRawRange raw[SIFT_TIER_PF_WINDOW_GRANULES];
		int			nraw = 0;
		uint32		hi = Min(part->hdr.ngranules, g + SIFT_TIER_PF_WINDOW_GRANULES);

		for (uint32 k = g; k < hi; k++)
			if (dir[k].data_len > 0 && (k == g || wanted == NULL || wanted(wanted_arg, k)))
				raw[nraw++] = (SiftTierRawRange) {.off = gs->off + dir[k].data_off,.len = dir[k].data_len};
		*next_g = hi;
		if (nraw > 0)
			sift_tier_pf_enqueue(*pf_slot, raw, nraw);
	}
	sift_tier_pf_advance(*pf_slot, gs->off + dir[g].data_off);
}
