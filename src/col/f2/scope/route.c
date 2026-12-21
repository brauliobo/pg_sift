/*
 * col/f2/scope/route.c - the granule mask of a scan for some keys of a summary (f2_scope_route.h), in the numbering of each part.
 */
#include "postgres.h"

#include "access/table.h"
#include "miscadmin.h"
#include "utils/memutils.h"

#include "core/cache_slot.h"
#include "core/cachebudget.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/horizon.h"
#include "core/page_io.h"
#include "core/popcount.h"
#include "col/compress.h"
#include "col/f2/cache.h"
#include "col/f2/f2.h"
#include "col/f2/part/format.h"
#include "col/f2/part/tags.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/scope.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/scope/route.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/store/store.h"

#define ROUTE_PACK_CHUNKED		3
#define ROUTE_PACK_CHUNKED64	4
#define ROUTE_CHUNK_PLANES		(UINT32_C(1) << 31)
#define ROUTE_CHUNK_BYTES		(64U * 1024)
#define ROUTE_CHUNK_SLOTS		16
#define ROUTE_INDEX_SLOTS		128
#define ROUTE_META_CACHE_SLOTS	8
#define ROUTE_CHUNK_NONE		UINT32_MAX

typedef struct RoutePackHdr
{
	uint8		alg;
	uint8		nspans;
	uint8		pad[2];
	uint32		rawlen;
} RoutePackHdr;

typedef struct RouteChunk
{
	uint32		off;
	uint32		len;
	uint32		crc;
} RouteChunk;

typedef struct RouteChunk64
{
	uint64		off;
	uint32		len;
	uint32		crc;
} RouteChunk64;

typedef struct RouteChunkSlot
{
	uint32		number;			/* ROUTE_CHUNK_NONE while its bytes are not those of a chunk whose checksum held */
	uint64		used;
	char	   *bytes;
} RouteChunkSlot;

typedef struct RouteScopeReader
{
	Relation	rel;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	MemoryContext cx;
	uint64		rawlen;
	uint32		nchunks;
	bool		wide;
	uint32		nspans;
	ScopePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	uint32		index_first;
	uint32		index_count;
	uint64		tick;
	RouteChunk64 index[ROUTE_INDEX_SLOTS];
	RouteChunkSlot slot[ROUTE_CHUNK_SLOTS];
	char	   *packed;
} RouteScopeReader;

typedef struct RouteMetaSlot
{
	SiftCacheSlot slot;
	RelFileLocator locator;
	uint32		relhash;
	uint16		scope_ord;
	uint64		meta_gen;
	BlockNumber header_blk;
	SiftScopeMeta meta;
	RouteScopeReader *reader;
} RouteMetaSlot;

static void route_slot_release(SiftCacheSlot *s);

static RouteMetaSlot route_meta_cache[ROUTE_META_CACHE_SLOTS];
static SiftPinCache route_pool = SIFT_PIN_CACHE(route_meta_cache, route_slot_release);
static bool route_meta_registered;

static uint64
route_index_offset(const RouteScopeReader *r)
{
	return r->wide ? sizeof(RoutePackHdr) + sizeof(uint64) : sizeof(RoutePackHdr) + r->nspans * sizeof(ScopePlaneSpan);
}

static RouteChunk64
route_chunk_index(RouteScopeReader *r, uint32 number)
{
	if (number < r->index_first || number - r->index_first >= r->index_count)
	{
		uint64		base = route_index_offset(r);

		r->index_first = number / ROUTE_INDEX_SLOTS * ROUTE_INDEX_SLOTS;
		r->index_count = Min(ROUTE_INDEX_SLOTS, r->nchunks - r->index_first);
		if (r->wide)
			sift_part_read_section_bytes(r->rel, r->part, r->sec, base + (uint64) r->index_first * sizeof(RouteChunk64),
										 r->index_count * sizeof(RouteChunk64), r->index);
		else
		{
			RouteChunk	entries[ROUTE_INDEX_SLOTS];

			sift_part_read_section_bytes(r->rel, r->part, r->sec, base + (uint64) r->index_first * sizeof(RouteChunk),
										 r->index_count * sizeof(RouteChunk), entries);
			for (uint32 i = 0; i < r->index_count; i++)
				r->index[i] = (RouteChunk64) {entries[i].off, entries[i].len, entries[i].crc};
		}
	}
	return r->index[number - r->index_first];
}

static const char *
route_chunk_get(RouteScopeReader *r, uint32 number)
{
	RouteChunkSlot *s = &r->slot[0];
	RouteChunk64 c;
	uint32		len;
	uint64		data_start = route_index_offset(r) + (uint64) r->nchunks * (r->wide ? sizeof(RouteChunk64) : sizeof(RouteChunk));
	bool		transposed;

	for (int i = 0; i < ROUTE_CHUNK_SLOTS; i++)
	{
		RouteChunkSlot *at = &r->slot[i];

		if (at->bytes != NULL && at->number == number)
		{
			at->used = ++r->tick;
			return at->bytes;
		}
		if (at->used < s->used)
			s = at;
	}
	c = route_chunk_index(r, number);
	transposed = (c.len & ROUTE_CHUNK_PLANES) != 0;
	c.len &= ~ROUTE_CHUNK_PLANES;
	len = Min(ROUTE_CHUNK_BYTES, r->rawlen - (uint64) number * ROUTE_CHUNK_BYTES);
	if (c.off < data_start || c.off > r->sec->len || c.len == 0 || c.len > len || c.len > r->sec->len - c.off || (transposed && (c.len == len || r->wide)))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope chunk directory entry.");
	if (s->bytes == NULL)
		s->bytes = MemoryContextAlloc(r->cx, ROUTE_CHUNK_BYTES);
	s->number = ROUTE_CHUNK_NONE;
	s->used = 0;
	if (c.len == len)
		sift_part_read_section_bytes(r->rel, r->part, r->sec, c.off, c.len, s->bytes);
	else
	{
		if (r->packed == NULL)
			r->packed = MemoryContextAlloc(r->cx, ROUTE_CHUNK_BYTES);
		sift_part_read_section_bytes(r->rel, r->part, r->sec, c.off, c.len, r->packed);
		sift_colz_require(SIFT_CC_ALG_ZSTD, "scope route chunk");
		if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, r->packed, c.len, s->bytes, len))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope chunk.");
		if (transposed)
		{
			memcpy(r->packed, s->bytes, len);
			if (!sift_scope_chunk_planes(s->bytes, r->packed, (uint64) number * ROUTE_CHUNK_BYTES, len, r->spans, r->nspans, false))
				SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope chunk plane layout.");
		}
	}
	if (c.crc != sift_crc32c(s->bytes, len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope chunk checksum mismatch.");
	s->number = number;
	s->used = ++r->tick;
	return s->bytes;
}

static void
route_scope_read(void *arg, uint64 off, uint64 len, void *out)
{
	RouteScopeReader *r = arg;
	char	   *dst = out;

	while (len != 0)
	{
		uint32		local = off % ROUTE_CHUNK_BYTES;
		uint32		take = Min(len, ROUTE_CHUNK_BYTES - local);
		const char *chunk = route_chunk_get(r, off / ROUTE_CHUNK_BYTES);

		memcpy(dst, chunk + local, take);
		off += take;
		dst += take;
		len -= take;
	}
}

static bool
route_open_chunked(Relation rel, const SiftPart *part, SiftScopeMeta *m, RouteScopeReader **out_reader)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_HDR);
	RoutePackHdr h;
	RouteScopeReader *reader;
	uint32		n;
	uint64		rawlen;
	bool		wide;
	SiftScopeSection obj = {0};

	if (sec == NULL || sec->len < sizeof(h))
		return false;
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(h), &h);
	wide = h.alg == ROUTE_PACK_CHUNKED64;
	if (h.alg != ROUTE_PACK_CHUNKED && !wide)
		return false;
	rawlen = h.rawlen;
	if (wide)
	{
		if (h.nspans != 0 || sec->len < sizeof(h) + sizeof(rawlen))
			return false;
		sift_part_read_section_bytes(rel, part, sec, sizeof(h), sizeof(rawlen), &rawlen);
	}
	if (rawlen == 0 || rawlen / ROUTE_CHUNK_BYTES >= UINT32_MAX || h.nspans > SIFT_SCOPE_SECTIONS_CAP)
		return false;
	n = rawlen / ROUTE_CHUNK_BYTES + (rawlen % ROUTE_CHUNK_BYTES != 0);
	reader = palloc0(sizeof(*reader));
	*reader = (RouteScopeReader) {.rel = rel,.part = part,.sec = sec,.cx = CurrentMemoryContext,.rawlen = rawlen,.nchunks = n,.nspans = h.nspans,.wide = wide};
	if (sec->len < route_index_offset(reader) + (uint64) n * (wide ? sizeof(RouteChunk64) : sizeof(RouteChunk)))
		return false;
	if (reader->nspans > 0)
		sift_part_read_section_bytes(rel, part, sec, sizeof(h), reader->nspans * sizeof(ScopePlaneSpan), reader->spans);
	if (!sift_scope_spans_valid(reader->spans, reader->nspans, rawlen))
		return false;
	obj = (SiftScopeSection) {.len = rawlen,.read = route_scope_read,.arg = reader};
	if (!sift_scope_meta_open_range(m, &obj, SIFT_SMETA_OPEN_LAZY_TOPK))
		return false;
	*out_reader = reader;
	return true;
}

static void
route_slot_release(SiftCacheSlot *s)
{
	RouteMetaSlot *slot = (RouteMetaSlot *) s;

	sift_scope_meta_close(&slot->meta);
	if (s->cx != NULL)
		sift_cache_delete_context(s->cx);
	*slot = (RouteMetaSlot) {0};
}

static bool
route_meta_hit(const SiftCacheSlot *s, const void *hashvalue)
{
	return sift_f2_inval_hits(((const RouteMetaSlot *) s)->relhash, *(const uint32 *) hashvalue);
}

static void
route_meta_invalidate(uint32 hashvalue)
{
	sift_pin_cache_drop_if(&route_pool, route_meta_hit, &hashvalue);
}

static const SiftCacheKind route_meta_kind = SIFT_PIN_CACHE_KIND("scope_reader", &route_pool, NULL);

/* The relation the readers of slot read through: rel while a statement holds it, NULL after */
static void
route_bind(RouteMetaSlot *slot, Relation rel)
{
	if (slot->reader != NULL)
		slot->reader->rel = rel;
	if (slot->meta.chunk_rebind != NULL && slot->meta.chunk_reader != NULL)
		slot->meta.chunk_rebind(slot->meta.chunk_reader, rel);
}

/* The summary of ref, pinned in the cache (*pin) or, when the cache keeps none, in local, which the caller owns (*pin NULL) */
static RouteMetaSlot *
route_meta_acquire(Relation rel, const SiftManifestScopeRef *ref, RouteMetaSlot *local, SiftCachePin **pin)
{
	MemoryContext cx,
				old;
	SiftPart   *part;
	RouteScopeReader *reader = NULL;
	SiftScopeMeta meta = {0};
	bool		ok = false;
	RouteMetaSlot *slot;

	if (!route_meta_registered)
	{
		sift_cache_register(&route_meta_kind);
		sift_f2_invalidator_register(route_meta_invalidate);
		route_meta_registered = true;
	}
	*pin = NULL;
	for (int i = 0; i < lengthof(route_meta_cache); i++)
	{
		slot = &route_meta_cache[i];
		if (sift_cache_slot_live(&slot->slot) && RelFileLocatorEquals(slot->locator, rel->rd_locator) &&
			slot->scope_ord == ref->scope_ord && slot->meta_gen == ref->meta_gen && slot->header_blk == ref->header_blk)
		{
			*pin = sift_pin_cache_pin(&route_pool, &slot->slot, CurrentMemoryContext);
			route_bind(slot, rel);
			return slot;
		}
	}
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope reader");
	old = MemoryContextSwitchTo(cx);
	part = sift_part_open(rel, ref->header_blk, ref->meta_gen, 0);
	ok = route_open_chunked(rel, part, &meta, &reader);
	if (!ok)
		ok = sift_f2_scope_open_part(rel, part, &meta, SIFT_SMETA_OPEN_LAZY_TOPK);
	MemoryContextSwitchTo(old);
	if (!ok)
	{
		MemoryContextDelete(cx);
		SIFT_CORRUPT(rel, "The summary of scope %d is damaged.", ref->scope_ord);
	}
	*local = (RouteMetaSlot) {.slot = {.cx = cx,.in_use = true},.meta = meta,.reader = reader};
	if (sift_cache_limit_bytes() == 0 || !sift_cache_room(MemoryContextMemAllocated(cx, true)) || (slot = (RouteMetaSlot *) sift_pin_cache_claim(&route_pool)) == NULL)
		return local;
	sift_cache_adopt(cx);
	sift_pin_cache_fill(&route_pool, &slot->slot, cx);
	*slot = (RouteMetaSlot) {.slot = slot->slot,.locator = rel->rd_locator,.relhash = sift_f2_rel_hash(rel),.scope_ord = ref->scope_ord,
		.meta_gen = ref->meta_gen,.header_blk = ref->header_blk,.meta = meta,.reader = reader};
	route_bind(slot, NULL);
	*pin = sift_pin_cache_pin(&route_pool, &slot->slot, CurrentMemoryContext);
	route_bind(slot, rel);
	if (!sift_cache_commit())
		sift_pin_cache_drop(&route_pool, &slot->slot);
	return slot;
}

static void
route_meta_release(RouteMetaSlot *slot, SiftCachePin *pin)
{
	if (slot == NULL)
		return;
	if (slot->slot.pins <= 1)
		route_bind(slot, NULL);
	if (pin != NULL)
		sift_pin_cache_unpin(pin);
	else
		route_slot_release(&slot->slot);
}

/* A router earns its cost when the keys take at most this share of the granules; above it the scan reads nearly all of them anyway */
#define ROUTE_MAX_SHARE_PCT		60

static int
part_by_gen(const void *a, const void *b)
{
	const SiftScopeRoutePart *x = a,
			   *y = b;

	if (x->part_gen != y->part_gen)
		return x->part_gen < y->part_gen ? -1 : 1;
	return x->phys_first < y->phys_first ? -1 : x->phys_first > y->phys_first;
}

static SiftScopeRouter *
router_of(Relation rel, const SiftScopeMeta *m, const SiftScopeReadMask *mask, const SiftPlanSnapshot *plan)
{
	SiftScopeRouter *r = palloc0(sizeof(SiftScopeRouter));

	r->mask = *mask;
	r->parts = palloc(Max(m->hdr.nparts, 1) * sizeof(SiftScopeRoutePart));
	for (uint32 e = 0; e < m->hdr.nparts; e++)
	{
		const SiftScopePartMapEntry *p = sift_scope_part_at(m, e, &(SiftScopePartMapEntry) {0});

		if (p->part_gen != 0)
			r->parts[r->nparts++] = (SiftScopeRoutePart) {p->part_gen, p->base_granule_idx,
				sift_v3_part_phys_first_at(m, e), p->ngranules,
				sift_rmask_want_span(mask, p->base_granule_idx, p->ngranules)};
	}
	qsort(r->parts, r->nparts, sizeof(SiftScopeRoutePart), part_by_gen);
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPlanPartList *list = &plan->partlists[i];

		r->parts_touched += sift_part_l0_head(rel, &plan->partitions[i]) != InvalidBlockNumber;
		for (int p = 0; p < list->nparts; p++)
			r->parts_touched += sift_scope_router_wants_part(r, list->parts[p].part_gen);
	}
	return r;
}

static void
member_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	const SiftZone z = sift_f2s_slot_zone(p, s, p->sc->member_leaf, g);

	h->member = (SiftScopeZone) {.min = z.min,.max = z.max,.has_min_max = !(z.flags & SIFT_ZONE_NONE)};
}

static void
timed_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	const SiftZone z = sift_f2s_slot_zone(p, s, p->sc->time_leaf, g);

	h->time = (SiftScopeZone) {.min = sift_scope_scale_time(z.min, p->sc->time_unit),.max = sift_scope_scale_time(z.max, p->sc->time_unit),.has_min_max = !(z.flags & SIFT_ZONE_NONE)};
	member_head(arg, gidx, h);
}

void
sift_f2s_read_mask(SiftF2ScopeParts *p, const SiftScopeMeta *m, const int64 *keys, uint32 nkeys, const int64 *changed, uint32 nchanged, const SiftScopeSpan *span, SiftScopeReadMask *mask)
{
	const SiftScopeGranSource src = {.arg = p,.head = span->all ? member_head : timed_head};

	sift_scope_rmask_build(m, keys, nkeys, changed, nchanged, &src, span, mask);
	SIFT_XS_MASK(mask->kept);
}

/* Date month maps store scaled microseconds. An existing map can wrap on dates outside that range. */
static bool
route_time_safe(Relation rel, const SiftPlanSnapshot *plan)
{
	const SiftF2Rel *f = sift_f2_rel(rel);

	for (int i = 0; i < SIFT_MANIFEST_TIME_COLS; i++)
		if (f->spec.time_cols[i] == f->spec.time_col)
		{
			const int64 unit = f->time_unit[i];
			const int flag = i == 0 ? SIFT_PARTENTRY_HAS_TIME0 : SIFT_PARTENTRY_HAS_TIME1;

			if (unit == 1)
				return true;
			for (int j = 0; j < plan->npartitions; j++)
			{
				const SiftPartitionEntry *e = &plan->partitions[j];

				if ((e->flags & flag) && (e->time_min[i] < PG_INT64_MIN / unit || e->time_max[i] > PG_INT64_MAX / unit))
					return false;
			}
			return true;
		}
	return false;
}

/* The parts the summary names, opened for the zones of their granules; NULL (the table closed) when one of them is gone */
static SiftF2ScopeParts *
named_parts_open(Relation rel, SiftF2Store *store, const SiftPlanSnapshot *plan, const SiftScopeMeta *m, const SiftF2ScopeCfg *cfg, Snapshot snap, Relation *heap)
{
	SiftF2ScopeParts *p;

	*heap = sift_f2s_is_table(store) ? rel : table_open(sift_scope_fact_oid(rel), AccessShareLock);
	p = sift_f2s_parts_new(rel, store, *heap, cfg, snap, NULL, m->hdr.nparts);
	if (sift_f2s_named_parts(p, plan, m) == 0)
		return p;
	if (*heap != rel)
		table_close(*heap, NoLock);
	return NULL;
}

static void
named_parts_close(Relation rel, Relation heap)
{
	if (heap != rel)
		table_close(heap, NoLock);
}

static bool
mask_worth(const SiftScopeReadMask *mask)
{
	return mask->kept * 100 <= (uint64) mask->n * ROUTE_MAX_SHARE_PCT;
}

typedef struct KeyAsk
{
	const int64 *keys;
	uint32		nkeys;
	SiftKeyMap *km;
	const SiftScopeSpan *span;
} KeyAsk;

typedef bool (*RouteMaskFn) (const SiftScopeStorage *storage, SiftF2Store *store, const SiftPlanSnapshot *plan, const SiftScopeMeta *m, int ord, Snapshot snap, const void *ask, SiftScopeReadMask *mask);

static bool
route_mask(const SiftScopeStorage *storage, SiftF2Store *store, const SiftPlanSnapshot *plan, const SiftScopeMeta *m, int ord, Snapshot snap, const void *arg, SiftScopeReadMask *mask)
{
	Relation	rel = storage->base;
	const KeyAsk *a = arg;
	const SiftScopeSpan all = SIFT_SPAN_ALL;
	const SiftScopeSpan *span = a->span;
	SiftF2ScopeCfg cfg;
	int64	   *changed;
	uint32		nchanged;

	sift_f2s_storage_cfg(storage, store, ord, &cfg);
	if (!span->all && !route_time_safe(rel, plan))
		span = &all;
	if (!sift_f2s_route_deltas_clear(rel, store, &cfg, !span->all, plan->manifest_version) ||
		!sift_f2s_pair_edits(storage->summaries, ord, m, snap, a->keys, a->nkeys, a->km, &changed, &nchanged))
		return false;
	if (nchanged == 0)
		sift_scope_rmask_build(m, a->keys, a->nkeys, NULL, 0, NULL, span, mask);
	else
	{
		SiftF2ScopeParts *p;
		Relation	heap;

		if (sift_f2s_mem_leaf(&store->schema->cols[cfg.member_leaf]) || (p = named_parts_open(rel, store, plan, m, &cfg, snap, &heap)) == NULL)
			return false;
		sift_f2s_read_mask(p, m, a->keys, a->nkeys, changed, nchanged, span, mask);
		named_parts_close(rel, heap);
	}
	return mask_worth(mask);
}

typedef void (*ScopeMetaCb)(const SiftScopeStorage *storage, SiftF2Store *store,
							const SiftPlanSnapshot *plan, const SiftScopeMeta *meta,
							int ord, Snapshot snap, void *arg);

static void
with_scope_meta(const SiftScopeStorage *storage, int ord, Snapshot snap,
				MemoryContext mcxt, const char *ctx_name, ScopeMetaCb cb, void *arg)
{
	Relation	rel = storage->base;
	Relation	summary = storage->summaries;
	SiftF2Store *store = sift_f2_store_open(rel);
	MemoryContext scratch,
				old;
	const SiftPlanSnapshot *plan;
	const SiftManifestScopeRef *ref;
	RouteMetaSlot local_slot = {0};
	RouteMetaSlot *volatile slot = NULL;
	SiftCachePin *volatile pin = NULL;

	if (sift_f2s_readiness(rel, snap) != SIFT_SCOPE_READY || (summary == rel && !sift_f2s_supported(rel, store, ord)))
		return;
	if (summary != rel)
	{
		sift_horizon_vacuum_read_begin(rel);
		sift_horizon_vacuum_read_begin(summary);
	}
	scratch = sift_mem_allocset_create(mcxt, ctx_name);
	old = MemoryContextSwitchTo(scratch);
	PG_TRY();
	{
		plan = sift_plan_cache_get(rel, scratch);
		ref = sift_scope_storage_ref(storage, plan, ord);
		if (ref != NULL)
		{
			SiftCachePin *held;

			slot = route_meta_acquire(summary, ref, &local_slot, &held);
			pin = held;
		}
		if (slot != NULL && sift_f2s_schema_matches(store, &slot->meta))
			cb(storage, store, plan, &slot->meta, ord, snap, arg);
	}
	PG_FINALLY();
	{
		route_meta_release(slot, pin);
		if (summary != rel)
		{
			sift_horizon_vacuum_read_end(summary);
			sift_horizon_vacuum_read_end(rel);
		}
		MemoryContextSwitchTo(old);
		MemoryContextDelete(scratch);
	}
	PG_END_TRY();
}

typedef struct BuildRouterArg
{
	RouteMaskFn	fn;
	const void *ask;
	MemoryContext mcxt;
	SiftScopeRouter *r;
} BuildRouterArg;

static void
build_router_cb(const SiftScopeStorage *storage, SiftF2Store *store,
				const SiftPlanSnapshot *plan, const SiftScopeMeta *meta,
				int ord, Snapshot snap, void *arg)
{
	BuildRouterArg *ba = (BuildRouterArg *) arg;
	SiftScopeReadMask mask;

	if (ba->fn(storage, store, plan, meta, ord, snap, ba->ask, &mask))
	{
		const Size bytes = Max((mask.n + UINT64CONST(63)) / 64, 1) * sizeof(uint64);

		MemoryContextSwitchTo(ba->mcxt);
		mask.want = memcpy(palloc(bytes), mask.want, bytes);
		ba->r = router_of(storage->base, meta, &mask, plan);
	}
}

static SiftScopeRouter *
build_router(const SiftScopeStorage *storage, int ord, Snapshot snap, RouteMaskFn fn, const void *ask, MemoryContext mcxt)
{
	BuildRouterArg ba = {fn, ask, mcxt, NULL};

	with_scope_meta(storage, ord, snap, mcxt, "sift scope router", build_router_cb, &ba);
	return ba.r;
}

static bool
i64_in_sorted(const int64 *arr, uint32 n, int64 val)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (arr[mid] == val)
			return true;
		if (arr[mid] < val)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

static bool
probe_members_with_meta(const SiftScopeStorage *storage, SiftF2Store *store, const SiftPlanSnapshot *plan,
						const SiftScopeMeta *m, int ord, Snapshot snap,
						const int64 *keys, uint32 nkeys, const int64 *members, uint32 nmembers, bool *keep)
{
	Relation	rel = storage->base;
	SiftF2ScopeCfg cfg;
	int64	   *changed = NULL;
	uint32		nchanged = 0;
	SiftScopePairMap *edits = NULL;
	SiftF2ScopeParts *p = NULL;
	Relation	heap = NULL;
	int64		kbuf[64];
	int64	   *skeys = kbuf;
	int64		ckbuf[64];
	int64	   *ckeys = ckbuf;
	uint32		ckcap = lengthof(ckbuf);

	if (m->pair_ckpt_v2.len == 0)
		return false;
	sift_f2s_storage_cfg(storage, store, ord, &cfg);
	if (!sift_f2s_pair_edits(storage->summaries, ord, m, snap, keys, nkeys, NULL, &changed, &nchanged))
		return false;
	if (nchanged > 0)
	{
		if (!(storage->summaries == rel ? sift_f2s_deltas_clear(rel, store, ord, plan->manifest_version) :
			  sift_f2s_cfg_deltas_clear(rel, store, &cfg, NULL, plan->manifest_version)))
			return false;
		if (sift_f2s_mem_leaf(&store->schema->cols[cfg.member_leaf]) ||
			(p = named_parts_open(rel, store, plan, m, &cfg, snap, &heap)) == NULL)
			return false;
		p->pair_changed = changed;
		p->npair_changed = nchanged;
		p->fkeys = keys;
		p->nfkeys = nkeys;
		edits = sift_f2s_probe_edited(p);
		named_parts_close(rel, heap);
		if (edits == NULL)
			return false;
		qsort(changed, nchanged, sizeof(int64), sift_cmp_i64);
	}
	if (nkeys > lengthof(kbuf))
	{
		SiftMemTracker mem;

		sift_mem_init(&mem, "sift scope probe keys", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 1);
		skeys = sift_mem_alloc(&mem, CurrentMemoryContext, (Size) nkeys * sizeof(int64));
	}
	memcpy(skeys, keys, nkeys * sizeof(int64));
	qsort(skeys, nkeys, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < nmembers; i++)
	{
		const int64 mem = members[i];
		bool		hit = false;

		if (nchanged > 0 && i64_in_sorted(changed, nchanged, mem))
		{
			SiftScopeOwners it = sift_spm_owners(edits, mem);
			uint32		kord;

			while (sift_spm_next(&it, &kord))
			{
				if (i64_in_sorted(skeys, nkeys, edits->scope_keys[kord]))
				{
					hit = true;
					break;
				}
			}
		}
		else
		{
			uint32		got = sift_pck2_lookup(&m->pair_ckpt_v2, mem, ckeys, ckcap);

			if (got > ckcap)
			{
				if (ckeys != ckbuf)
					pfree(ckeys);
				ckcap = got;
				ckeys = palloc_array(int64, ckcap);
				got = sift_pck2_lookup(&m->pair_ckpt_v2, mem, ckeys, ckcap);
			}
			for (uint32 j = 0; j < got; j++)
			{
				if (i64_in_sorted(skeys, nkeys, ckeys[j]))
				{
					hit = true;
					break;
				}
			}
		}
		keep[i] = hit;
	}
	if (edits != NULL)
		sift_spm_free(edits);
	if (ckeys != ckbuf)
		pfree(ckeys);
	if (skeys != kbuf)
		pfree(skeys);
	return true;
}

typedef struct ProbeMembersArg
{
	const int64 *keys;
	uint32		nkeys;
	const int64 *members;
	uint32		nmembers;
	bool	   *keep;
	bool		ok;
} ProbeMembersArg;

static void
probe_members_cb(const SiftScopeStorage *storage, SiftF2Store *store,
				 const SiftPlanSnapshot *plan, const SiftScopeMeta *meta,
				 int ord, Snapshot snap, void *arg)
{
	ProbeMembersArg *pa = (ProbeMembersArg *) arg;

	pa->ok = probe_members_with_meta(storage, store, plan, meta, ord, snap,
									 pa->keys, pa->nkeys, pa->members, pa->nmembers, pa->keep);
}

bool
sift_f2_scope_probe_members(const SiftScopeStorage *storage, int ord, Snapshot snap,
							const int64 *keys, uint32 nkeys, const int64 *members, uint32 nmembers, bool *keep)
{
	ProbeMembersArg pa = {keys, nkeys, members, nmembers, keep, false};

	if (nkeys == 0 || nmembers == 0)
	{
		if (nmembers > 0)
			memset(keep, 0, nmembers * sizeof(bool));
		return true;
	}
	with_scope_meta(storage, ord, snap, CurrentMemoryContext, "sift scope probe members", probe_members_cb, &pa);
	return pa.ok;
}

SiftScopeRouter *
sift_f2_scope_build_router_storage(const SiftScopeStorage *storage, int ord, Snapshot snap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, const SiftScopeSpan *span, MemoryContext mcxt)
{
	const KeyAsk ask = {keys, nkeys, km, span};

	return build_router(storage, ord, snap, route_mask, &ask, mcxt);
}

SiftScopeRouter *
sift_f2_scope_build_router(Relation rel, int ord, Snapshot snap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, const SiftScopeSpan *span, MemoryContext mcxt)
{
	return sift_f2_scope_build_router_storage(&(SiftScopeStorage) {rel, rel}, ord, snap, keys, nkeys, km, span, mcxt);
}

typedef struct MemberAsk
{
	const int64 *members;
	uint32		n;
} MemberAsk;

/*
 * The granules that may hold a row of the members: those of their keys (a granule holds a row of a member of a key only where the summary names it for the key; a member in several keys
 * only where every one of its keys names it), and for a member of no key every granule whose member zone holds it. Only for an integer member, every row in the summary (no null filter) and
 * the pairs kept with it.
 */
static bool
member_mask(const SiftScopeStorage *storage, SiftF2Store *store, const SiftPlanSnapshot *plan, const SiftScopeMeta *m, int ord, Snapshot snap, const void *arg, SiftScopeReadMask *mask)
{
	const MemberAsk *a = (const MemberAsk *) arg;
	Relation	rel = storage->base;
	SiftF2ScopeCfg cfg;
	int64	   *keys, *keyless;
	uint32		nkeys, nkeyless;
	SiftScopeMultiKeyList multi;

	sift_f2s_storage_cfg(storage, store, ord, &cfg);
	if ((m->pair_ckpt_v2.len == 0 && m->member_keys.len == 0) || (m->hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_CODED_MEM)) || store->schema->cols[cfg.member_leaf].store != SIFT_COLS_INT ||
		!sift_f2s_route_deltas_clear(rel, store, &cfg, false, plan->manifest_version))
		return false;
	sift_scope_route_members_keys(m, a->members, a->n, &keys, &nkeys, &multi, &keyless, &nkeyless);
	if (nkeyless == 0)
		sift_scope_rmask_members(m, keys, nkeys, NULL, 0, NULL, mask);
	else
	{
		Relation	heap;
		SiftF2ScopeParts *p = named_parts_open(rel, store, plan, m, &cfg, snap, &heap);

		if (p == NULL)
			return false;
		sift_scope_rmask_members(m, keys, nkeys, keyless, nkeyless, &(SiftScopeGranSource) {.arg = p,.head = member_head}, mask);
		named_parts_close(rel, heap);
	}
	if (multi.nmulti > 0)
	{
		const uint32 words = (uint32) ((mask->n + 63) / 64);
		bool		added = false;

		for (uint32 j = 0; j < multi.nmulti; j++)
		{
			const int64 *mk = multi.keys + multi.offs[j];
			const uint32 cnt = multi.cnts[j];
			bool		covered = false;
			SiftScopeReadMask inter;

			for (uint32 q = 0; q < cnt; q++)
				if (sift_scope_i64_contains(keys, nkeys, mk[q]))
				{
					covered = true;
					break;
				}
			if (covered)
				continue;
			sift_scope_rmask_members(m, &mk[0], 1, NULL, 0, NULL, &inter);
			for (uint32 q = 1; q < cnt; q++)
			{
				SiftScopeReadMask km;

				sift_scope_rmask_members(m, &mk[q], 1, NULL, 0, NULL, &km);
				for (uint32 w = 0; w < words; w++)
					inter.want[w] &= km.want[w];
				pfree(km.want);
			}
			for (uint32 w = 0; w < words; w++)
				mask->want[w] |= inter.want[w];
			pfree(inter.want);
			added = true;
		}
		if (added)
		{
			mask->kept = 0;
			for (uint32 w = 0; w < words; w++)
				mask->kept += (uint64) sift_pc64(mask->want[w]);
		}
	}
	return mask_worth(mask);
}

SiftScopeRouter *
sift_f2_scope_build_member_router_storage(const SiftScopeStorage *storage, int ord, Snapshot snap, const int64 *members, uint32 nmembers, MemoryContext mcxt)
{
	const MemberAsk ask = {members, nmembers};

	return build_router(storage, ord, snap, member_mask, &ask, mcxt);
}

/* The router of scope ord for the members of an IN list (pred) of its member leaf; NULL when it is another leaf's or the scope does not route it */
static SiftScopeRouter *
member_list_router(Relation rel, SiftF2Store *store, int ord, Snapshot snap, const SiftColPred *pred, MemoryContext mcxt)
{
	SiftF2ScopeCfg cfg;
	MemberAsk	ask = {0};
	int64	   *members;
	SiftScopeRouter *r;

	if (pred->op != SIFT_COLOP_IN || !sift_f2s_supported(rel, store, ord))
		return NULL;
	sift_f2s_cfg(rel, store, ord, &cfg);
	if (cfg.member_leaf != pred->col)
		return NULL;
	/* check-memory: allow the constants of one IN list of the statement */
	members = palloc(Max(pred->nvals, 1) * sizeof(int64));
	for (int v = 0; v < pred->nvals; v++)
		if (!pred->vals[v].isnull)
			members[ask.n++] = pred->vals[v].v.i;
	ask.members = members;
	ask.n = sift_i64_sort_unique(members, ask.n);
	r = build_router(&(SiftScopeStorage) {rel, rel}, ord, snap, member_mask, &ask, mcxt);
	pfree(members);
	return r;
}

SiftScopeRouter *
sift_f2_scope_member_router(Relation rel, Snapshot snap, const SiftColPred *preds, int npreds, MemoryContext mcxt)
{
	SiftF2Store *store;
	SiftScopeRouter *r = NULL;

	if (!sift_f2_scope_ops.readable(rel))
		return NULL;
	store = sift_f2_store_open(rel);
	for (int i = 0; r == NULL && i < npreds; i++)
		for (int ord = 0; r == NULL && ord < sift_f2s_nscopes(store); ord++)
			r = member_list_router(rel, store, ord, snap, &preds[i], mcxt);
	return r;
}

static const SiftScopeRoutePart *
route_part_runs(const SiftScopeRouter *r, uint64 part_gen, uint32 *nruns)
{
	uint32		lo = 0,
				hi = r->nparts,
				end;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (r->parts[mid].part_gen < part_gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == r->nparts || r->parts[lo].part_gen != part_gen)
	{
		*nruns = 0;
		return NULL;
	}
	end = lo + 1;
	while (end < r->nparts && r->parts[end].part_gen == part_gen)
		end++;
	*nruns = end - lo;
	return &r->parts[lo];
}

static bool
route_runs_cover(const SiftScopeRoutePart *p, uint32 nruns, uint32 ngranules)
{
	uint32		cur = 0;

	for (uint32 i = 0; i < nruns && cur < ngranules; i++)
	{
		if (p[i].phys_first != cur)
			return false;
		cur += Min(ngranules - cur, p[i].ngranules);
	}
	return cur >= ngranules;
}

uint32
sift_scope_router_nparts(const SiftScopeRouter *r) { return r->parts_touched; }

uint32
sift_scope_router_part_ngranules(const SiftScopeRouter *r, uint64 part_gen)
{
	uint32		nruns,
				total = 0;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	for (uint32 i = 0; i < nruns; i++)
		total += p[i].ngranules;
	return total;
}

bool
sift_scope_router_equal(const SiftScopeRouter *a, const SiftScopeRouter *b)
{
	uint32		words;

	if (a == b)
		return true;
	if (a == NULL || b == NULL || a->mask.n != b->mask.n || a->mask.kept != b->mask.kept || a->nparts != b->nparts)
		return false;
	words = (uint32) ((a->mask.n + 63) / 64);
	if (words > 0 && memcmp(a->mask.want, b->mask.want, (Size) words * sizeof(uint64)) != 0)
		return false;
	for (uint32 i = 0; i < a->nparts; i++)
		if (a->parts[i].part_gen != b->parts[i].part_gen || a->parts[i].base != b->parts[i].base ||
			a->parts[i].phys_first != b->parts[i].phys_first ||
			a->parts[i].ngranules != b->parts[i].ngranules || a->parts[i].wanted != b->parts[i].wanted)
			return false;
	return true;
}

bool
sift_scope_router_wants_part(const SiftScopeRouter *r, uint64 part_gen)
{
	uint32		nruns;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	if (p == NULL)
		return true;
	for (uint32 i = 0; i < nruns; i++)
		if (p[i].wanted)
			return true;
	return false;
}

bool
sift_scope_router_wants(const SiftScopeRouter *r, uint64 part_gen, uint32 granule)
{
	uint32		nruns;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	if (p == NULL)
		return true;
	for (uint32 i = 0; i < nruns; i++)
	{
		if (granule < p[i].phys_first)
			return true;
		if (granule - p[i].phys_first < p[i].ngranules)
			return sift_rmask_want(&r->mask, p[i].base + (granule - p[i].phys_first));
	}
	return true;
}

static bool
sift_scope_router_wants_any(const SiftScopeReadMask *mask, const SiftScopeRoutePart *p, uint32 nruns, uint32 lo, uint32 hi)
{
	uint32		cur = lo;

	for (uint32 i = 0; i < nruns && cur < hi; i++)
	{
		const uint32 run_end = p[i].phys_first + p[i].ngranules;

		if (run_end <= cur)
			continue;
		if (p[i].phys_first > cur)
			return true;
		{
			const uint32 ov_hi = Min(run_end, hi);

			if (sift_rmask_want_span(mask, p[i].base + (cur - p[i].phys_first), ov_hi - cur))
				return true;
			cur = ov_hi;
		}
	}
	return cur < hi;
}

int
sift_scope_router_filter_spans(const SiftScopeRouter *r, uint64 part_gen, uint32 spans[][2], int nspans)
{
	uint32		nruns;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);
	int			n = 0;

	if (p == NULL)
		return nspans;
	for (int i = 0; i < nspans; i++)
		if (sift_scope_router_wants_any(&r->mask, p, nruns, spans[i][0], spans[i][1]))
			spans[n][0] = spans[i][0], spans[n++][1] = spans[i][1];
	return n;
}

uint32
sift_scope_router_part_granules(const SiftScopeRouter *r, uint64 part_gen, uint32 ngranules, uint32 *out, uint32 max)
{
	uint32		nruns,
				n = 0,
				cur = 0;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	if (p == NULL || !route_runs_cover(p, nruns, ngranules))
		return UINT32_MAX;
	for (uint32 i = 0; i < nruns && cur < ngranules; i++)
	{
		const uint32 take = Min(ngranules - cur, p[i].ngranules);

		for (uint32 g = 0; g < take;)
		{
			const uint32 pos = p[i].base + g;
			const uint32 offset = pos & 63;
			const uint32 bits = Min(take - g, 64 - offset);
			uint64		word = (r->mask.want[pos >> 6] >> offset) & (bits == 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << bits) - 1);

			while (word != 0)
			{
				const uint32 bit = (uint32) pg_rightmost_one_pos64(word);

				if (n == max)
					return max + 1;
				out[n++] = cur + g + bit;
				word &= word - 1;
			}
			g += bits;
		}
		cur += take;
	}
	return n;
}

bool
sift_scope_router_sparse(const SiftScopeRouter *r, uint64 part_gen, uint32 ngranules)
{
	uint32		nruns,
				cur = 0,
				n = 0;
	const SiftScopeRoutePart *p = route_part_runs(r, part_gen, &nruns);

	if (p == NULL || !route_runs_cover(p, nruns, ngranules))
		return ngranules <= 8;
	for (uint32 i = 0; i < nruns && cur < ngranules && n <= 8; i++)
	{
		const uint32 take = Min(ngranules - cur, p[i].ngranules);

		for (uint32 g = p[i].base, end = g + take; g < end && n <= 8;)
		{
			const uint32 offset = g & 63;
			const uint32 bits = Min(end - g, 64 - offset);

			n += sift_pc64((r->mask.want[g >> 6] >> offset) << (64 - bits));
			g += bits;
		}
		cur += take;
	}
	return n <= 8;
}
