/*
 * col/f2/scope/route.c - the granule mask of a scan for some keys of a summary (f2_scope_route.h), in the numbering of each part.
 */
#include "postgres.h"

#include "access/table.h"
#include "miscadmin.h"
#include "utils/memutils.h"

#include "core/cachebudget.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/popcount.h"
#include "col/compress.h"
#include "col/f2/cache.h"
#include "col/f2/f2.h"
#include "col/f2/part/format.h"
#include "col/f2/part/tags.h"
#include "col/f2/scope/scope.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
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

typedef struct RoutePackHdr
{
	uint8		alg;
	uint8		nspans;
	uint8		pad[2];
	uint32		rawlen;
} RoutePackHdr;

typedef struct RoutePlaneSpan
{
	uint32		off;
	uint32		nrec;
	uint32		width;
} RoutePlaneSpan;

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
	uint32		number;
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
	RoutePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	uint32		index_first;
	uint32		index_count;
	uint64		tick;
	RouteChunk64 index[ROUTE_INDEX_SLOTS];
	RouteChunkSlot slot[ROUTE_CHUNK_SLOTS];
	char	   *packed;
} RouteScopeReader;

typedef struct RouteMetaSlot
{
	Oid			relid;
	RelFileLocator locator;
	uint32		relhash;
	uint16		scope_ord;
	uint64		meta_gen;
	BlockNumber header_blk;
	MemoryContext cx;
	SiftScopeMeta meta;
	RouteScopeReader *reader;
	uint64		used;
	int			pins;
	bool		stale;
	bool		cached;
} RouteMetaSlot;

static RouteMetaSlot route_meta_cache[ROUTE_META_CACHE_SLOTS];
static bool route_meta_registered;

static uint64
route_index_offset(const RouteScopeReader *r)
{
	return r->wide ? sizeof(RoutePackHdr) + sizeof(uint64) : sizeof(RoutePackHdr) + r->nspans * sizeof(RoutePlaneSpan);
}

static void
route_planes_move(char *to, const char *from, const RoutePlaneSpan *s, bool put)
{
	for (uint64 r = 0; r < s->nrec; r++)
		for (uint32 b = 0; b < s->width; b++)
		{
			const uint64 rec = r * s->width + b,
						plane = b * s->nrec + r;

			to[put ? plane : rec] = from[put ? rec : plane];
		}
}

static bool
route_chunk_planes(char *to, const char *from, uint32 off, uint32 len, const RoutePlaneSpan *spans, uint32 nspans)
{
	bool		moved = false;

	for (uint32 i = 0; i < nspans; i++)
	{
		const RoutePlaneSpan *s = &spans[i];
		uint32		first,
					end;

		if (off + len <= s->off || off >= s->off + (uint64) s->nrec * s->width)
			continue;
		first = off <= s->off ? 0 : (off - s->off + s->width - 1) / s->width;
		end = Min(s->nrec, (off + len - s->off) / s->width);
		if (end <= first + 1)
			continue;
		if (!moved)
			memcpy(to, from, len);
		moved = true;
		{
			uint32		at = s->off + first * s->width - off;

			route_planes_move(to + at, from + at, &(RoutePlaneSpan) {.nrec = end - first,.width = s->width}, false);
		}
	}
	return moved;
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
	if (c.len == len)
		sift_part_read_section_bytes(r->rel, r->part, r->sec, c.off, c.len, s->bytes);
	else
	{
		if (r->packed == NULL)
			r->packed = MemoryContextAlloc(r->cx, ROUTE_CHUNK_BYTES);
		sift_part_read_section_bytes(r->rel, r->part, r->sec, c.off, c.len, r->packed);
		if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, r->packed, c.len, s->bytes, len))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope chunk.");
		if (transposed)
		{
			memcpy(r->packed, s->bytes, len);
			if (!route_chunk_planes(s->bytes, r->packed, number * ROUTE_CHUNK_BYTES, len, r->spans, r->nspans))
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
		sift_part_read_section_bytes(rel, part, sec, sizeof(h), reader->nspans * sizeof(RoutePlaneSpan), reader->spans);
	for (uint32 i = 0; i < reader->nspans; i++)
	{
		const RoutePlaneSpan *s = &reader->spans[i];

		if (s->width == 0 || s->width > ROUTE_CHUNK_BYTES || s->off + (uint64) s->nrec * s->width > h.rawlen)
			return false;
	}
	obj = (SiftScopeSection) {.len = rawlen,.read = route_scope_read,.arg = reader};
	if (!sift_scope_meta_open_range(m, &obj, SIFT_SMETA_OPEN_LAZY_TOPK))
		return false;
	*out_reader = reader;
	return true;
}

static void
route_slot_drop(RouteMetaSlot *slot)
{
	sift_scope_meta_close(&slot->meta);
	if (slot->cx != NULL)
		sift_cache_delete_context(slot->cx);
	*slot = (RouteMetaSlot) {0};
}

static RouteMetaSlot *
route_meta_oldest_slot(bool vacant)
{
	RouteMetaSlot *oldest = NULL;

	for (int i = 0; i < lengthof(route_meta_cache); i++)
	{
		RouteMetaSlot *slot = &route_meta_cache[i];

		if (slot->cx == NULL)
		{
			if (vacant)
				return slot;
			continue;
		}
		if (slot->pins == 0 && (oldest == NULL || slot->used < oldest->used))
			oldest = slot;
	}
	return oldest;
}

static uint64
route_meta_oldest(void)
{
	const RouteMetaSlot *slot = route_meta_oldest_slot(false);

	return slot != NULL ? slot->used : UINT64_MAX;
}

static bool
route_meta_evict_one(void)
{
	RouteMetaSlot *slot = route_meta_oldest_slot(false);

	if (slot == NULL)
		return false;
	route_slot_drop(slot);
	return true;
}

static void
route_meta_evict_all(void)
{
	for (int i = 0; i < lengthof(route_meta_cache); i++)
		if (route_meta_cache[i].cx != NULL && route_meta_cache[i].pins == 0)
			route_slot_drop(&route_meta_cache[i]);
}

static void
route_meta_invalidate(uint32 hashvalue)
{
	for (int i = 0; i < lengthof(route_meta_cache); i++)
	{
		RouteMetaSlot *slot = &route_meta_cache[i];

		if (slot->cx != NULL && sift_f2_inval_hits(slot->relhash, hashvalue))
		{
			if (slot->pins == 0)
				route_slot_drop(slot);
			else
				slot->stale = true;
		}
	}
}

static const SiftCacheKind route_meta_kind = {"scope_reader", route_meta_oldest, route_meta_evict_one, route_meta_evict_all};

static RouteMetaSlot *
route_meta_acquire(Relation rel, const SiftManifestScopeRef *ref, RouteMetaSlot *local)
{
	Oid			relid = RelationGetRelid(rel);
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
	for (int i = 0; i < lengthof(route_meta_cache); i++)
	{
		slot = &route_meta_cache[i];
		if (slot->cx != NULL && !slot->stale && RelFileLocatorEquals(slot->locator, rel->rd_locator) &&
			slot->scope_ord == ref->scope_ord && slot->meta_gen == ref->meta_gen && slot->header_blk == ref->header_blk)
		{
			slot->pins++;
			slot->used = sift_cache_tick();
			if (slot->reader != NULL)
				slot->reader->rel = rel;
			if (slot->meta.chunk_rebind != NULL && slot->meta.chunk_reader != NULL)
				slot->meta.chunk_rebind(slot->meta.chunk_reader, rel);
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
	if (sift_backend_cache_kb > 0 && sift_cache_room(MemoryContextMemAllocated(cx, true)) &&
		(slot = route_meta_oldest_slot(true)) != NULL)
	{
		route_slot_drop(slot);
		*slot = (RouteMetaSlot) {
			.relid = relid,
			.locator = rel->rd_locator,
			.relhash = sift_f2_rel_hash(rel),
			.scope_ord = ref->scope_ord,
			.meta_gen = ref->meta_gen,
			.header_blk = ref->header_blk,
			.cx = cx,
			.meta = meta,
			.reader = reader,
			.used = sift_cache_tick(),
			.pins = 1,
			.cached = true
		};
		sift_cache_adopt(cx);
		if (!sift_cache_commit())
		{
			slot->cached = false;
			*local = *slot;
			*slot = (RouteMetaSlot) {0};
			MemoryContextSetParent(cx, CurrentMemoryContext);
			return local;
		}
		return slot;
	}
	*local = (RouteMetaSlot) {.cx = cx,.meta = meta,.reader = reader,.pins = 1,.cached = false};
	return local;
}

static void
route_meta_release(RouteMetaSlot *slot)
{
	if (slot == NULL)
		return;
	if (slot->pins > 0)
		slot->pins--;
	if (slot->pins == 0)
	{
		if (slot->reader != NULL)
			slot->reader->rel = NULL;
		if (slot->meta.chunk_rebind != NULL && slot->meta.chunk_reader != NULL)
			slot->meta.chunk_rebind(slot->meta.chunk_reader, NULL);
		if (!slot->cached || slot->stale)
			route_slot_drop(slot);
	}
}

/* A router earns its cost when the keys take at most this share of the granules; above it the scan reads nearly all of them anyway */
#define ROUTE_MAX_SHARE_PCT		60

static int
part_by_gen(const void *a, const void *b)
{
	const SiftScopeRoutePart *x = a,
			   *y = b;

	return x->part_gen < y->part_gen ? -1 : x->part_gen > y->part_gen;
}

static SiftScopeRouter *
router_of(const SiftScopeMeta *m, const SiftScopeReadMask *mask, const SiftPlanSnapshot *plan)
{
	SiftScopeRouter *r = palloc0(sizeof(SiftScopeRouter));

	r->mask = *mask;
	r->parts = palloc(Max(m->hdr.nparts, 1) * sizeof(SiftScopeRoutePart));
	for (uint32 e = 0; e < m->hdr.nparts; e++)
	{
		const SiftScopePartMapEntry *p = sift_scope_part_at(m, e, &(SiftScopePartMapEntry) {0});

		if (p->part_gen != 0)
			r->parts[r->nparts++] = (SiftScopeRoutePart) {p->part_gen, p->base_granule_idx, p->ngranules,
				sift_rmask_want_span(mask, p->base_granule_idx, p->ngranules)};
	}
	qsort(r->parts, r->nparts, sizeof(SiftScopeRoutePart), part_by_gen);
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPlanPartList *list = &plan->partlists[i];

		r->parts_touched += plan->partitions[i].l0_slab_blk != InvalidBlockNumber;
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

typedef bool (*RouteMaskFn) (Relation rel, SiftF2Store *store, const SiftPlanSnapshot *plan, const SiftScopeMeta *m, int ord, Snapshot snap, const void *ask, SiftScopeReadMask *mask);

static bool
route_mask(Relation rel, SiftF2Store *store, const SiftPlanSnapshot *plan, const SiftScopeMeta *m, int ord, Snapshot snap, const void *arg, SiftScopeReadMask *mask)
{
	const KeyAsk *a = arg;
	const SiftManifestRead mr = {.entries = plan->partitions,.n = plan->npartitions,.version = plan->manifest_version};
	const SiftScopeSpan all = SIFT_SPAN_ALL;
	const SiftScopeSpan *span = a->span;
	SiftF2ScopeCfg cfg;
	int64	   *changed;
	uint32		nchanged;

	if (!sift_f2s_deltas_clear(rel, store, ord, &mr) || !sift_f2s_pair_edits(rel, ord, m, snap, a->keys, a->nkeys, a->km, &changed, &nchanged))
		return false;
	if (!span->all && !route_time_safe(rel, plan))
		span = &all;
	if (nchanged == 0)
		sift_scope_rmask_build(m, a->keys, a->nkeys, NULL, 0, NULL, span, mask);
	else
	{
		SiftF2ScopeParts *p;
		Relation	heap;

		sift_f2s_cfg(rel, store, ord, &cfg);
		if (sift_f2s_mem_leaf(&store->schema->cols[cfg.member_leaf]) || (p = named_parts_open(rel, store, plan, m, &cfg, snap, &heap)) == NULL)
			return false;
		sift_f2s_read_mask(p, m, a->keys, a->nkeys, changed, nchanged, span, mask);
		named_parts_close(rel, heap);
	}
	return mask_worth(mask);
}

static SiftScopeRouter *
build_router(Relation rel, int ord, Snapshot snap, RouteMaskFn fn, const void *ask, MemoryContext mcxt)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	MemoryContext scratch,
				old;
	const SiftPlanSnapshot *plan;
	const SiftManifestScopeRef *ref;
	SiftScopeReadMask mask;
	SiftScopeRouter *r = NULL;
	RouteMetaSlot local_slot = {0};
	RouteMetaSlot *slot = NULL;

	if (snap->snapshot_type != SNAPSHOT_MVCC || sift_f2s_unreadable(rel, store, snap) || !sift_f2s_supported(rel, store, ord))
		return NULL;
	scratch = sift_mem_allocset_create(mcxt, "sift scope router");
	old = MemoryContextSwitchTo(scratch);
	PG_TRY();
	{
		plan = sift_plan_cache_get(rel, scratch);
		ref = sift_f2_scope_ref(plan, ord);
		if (ref != NULL)
			slot = route_meta_acquire(rel, ref, &local_slot);
		if (slot != NULL && sift_f2s_schema_matches(store, &slot->meta) && fn(rel, store, plan, &slot->meta, ord, snap, ask, &mask))
		{
			const Size bytes = Max((mask.n + UINT64CONST(63)) / 64, 1) * sizeof(uint64);

			MemoryContextSwitchTo(mcxt);
			mask.want = memcpy(palloc(bytes), mask.want, bytes);
			r = router_of(&slot->meta, &mask, plan);
		}
	}
	PG_FINALLY();
	{
		route_meta_release(slot);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(scratch);
	}
	PG_END_TRY();
	return r;
}

SiftScopeRouter *
sift_f2_scope_build_router(Relation rel, int ord, Snapshot snap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, const SiftScopeSpan *span, MemoryContext mcxt)
{
	const KeyAsk ask = {keys, nkeys, km, span};

	return build_router(rel, ord, snap, route_mask, &ask, mcxt);
}

typedef struct MemberAsk
{
	const int64 *members;
	uint32		n;
} MemberAsk;

static inline uint64
mroute_pad8(uint64 n)
{
	return (n + 7) & ~UINT64CONST(7);
}

/* Batch sorted SEC_SCOPE_MEMBER_KEYS lookups over one open header, monotonic fence cursor, and cached 256-id block */
static void
members_keys(const SiftScopeMeta *m, const MemberAsk *a, int64 **keys, uint32 *nkeys, int64 **keyless, uint32 *nkeyless)
{
	const SiftScopeSection *s = &m->member_keys;
	SiftEntRouteHeader h;
	uint64		keys_off, fences_off, ids_off, refs_off, over_off, base_len;
	uint32		cap = Max(a->n, 16);
	uint32		cur_f = 0, blk_f = UINT32_MAX, blk_cnt = 0;
	int64		blk_ids[SIFT_ENT_ROUTE_FENCE];

	/* check-memory: allow the members of one IN list of the statement and the keys the summary gives them */
	*keys = palloc(cap * sizeof(int64));
	/* check-memory: allow the members of one IN list of the statement */
	*keyless = palloc(Max(a->n, 1) * sizeof(int64));
	*nkeys = *nkeyless = 0;
	if (a->n == 0)
		return;
	if (s->len < sizeof(h))
		goto all_keyless;
	sift_scope_bytes_read(s, 0, sizeof(h), &h);
	base_len = sizeof(h) + (uint64) 8 * h.nhome_keys + (uint64) 8 * h.nfences + (uint64) 8 * h.nentities +
		mroute_pad8((uint64) 4 * h.nentities) + mroute_pad8((uint64) 4 * h.noverflow);
	if (h.magic != SIFT_ENT_ROUTE_MAGIC || h.version != SIFT_ENT_ROUTE_VER ||
		(h.flags & ~SIFT_ENT_ROUTE_HAS_PARTS) != 0 || h.nentities == 0 ||
		h.nfences != ((uint64) h.nentities + SIFT_ENT_ROUTE_FENCE - 1) / SIFT_ENT_ROUTE_FENCE ||
		((h.flags & SIFT_ENT_ROUTE_HAS_PARTS) ? base_len + sizeof(SiftEntRoutePartsHdr) > s->len : base_len != s->len))
		goto all_keyless;
	keys_off = sizeof(h);
	fences_off = keys_off + (uint64) 8 * h.nhome_keys;
	ids_off = fences_off + (uint64) 8 * h.nfences;
	refs_off = ids_off + (uint64) 8 * h.nentities;
	over_off = refs_off + mroute_pad8((uint64) 4 * h.nentities);
	for (uint32 i = 0; i < a->n; i++)
	{
		const int64 mem = a->members[i];
		uint32		lo = cur_f, hi = h.nfences, f, b_lo, b_hi;

		CHECK_FOR_INTERRUPTS();
		while (lo < hi)
		{
			const uint32 mid = lo + (hi - lo) / 2;
			int64		fence;

			sift_scope_bytes_read(s, fences_off + (uint64) mid * 8, 8, &fence);
			if (fence <= mem)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo == 0)
		{
			(*keyless)[(*nkeyless)++] = mem;
			continue;
		}
		f = cur_f = lo - 1;
		if (f != blk_f)
		{
			blk_cnt = Min((uint32) SIFT_ENT_ROUTE_FENCE, h.nentities - f * SIFT_ENT_ROUTE_FENCE);
			sift_scope_bytes_read(s, ids_off + (uint64) f * SIFT_ENT_ROUTE_FENCE * 8, (uint64) blk_cnt * 8, blk_ids);
			blk_f = f;
		}
		for (b_lo = 0, b_hi = blk_cnt; b_lo < b_hi;)
		{
			const uint32 mid = b_lo + (b_hi - b_lo) / 2;

			if (blk_ids[mid] < mem)
				b_lo = mid + 1;
			else
				b_hi = mid;
		}
		if (b_lo == blk_cnt || blk_ids[b_lo] != mem)
		{
			(*keyless)[(*nkeyless)++] = mem;
			continue;
		}
		{
			const uint32 at = f * SIFT_ENT_ROUTE_FENCE + b_lo;
			uint32		ref, cnt = 1, off = 0;

			sift_scope_bytes_read(s, refs_off + (uint64) at * 4, 4, &ref);
			if (ref & SIFT_ENT_ROUTE_MULTI)
			{
				off = ref & ~SIFT_ENT_ROUTE_MULTI;
				if (off >= h.noverflow)
					goto all_keyless;
				sift_scope_bytes_read(s, over_off + (uint64) off++ * 4, 4, &cnt);
				if (cnt == 0 || cnt > h.noverflow - off)
					goto all_keyless;
			}
			else if (ref >= h.nhome_keys)
				goto all_keyless;
			if (*nkeys + cnt > cap)
			{
				cap = 2 * cap + cnt;
				/* check-memory: allow the keys the summary gives the members of one IN list */
				*keys = repalloc(*keys, cap * sizeof(int64));
			}
			for (uint32 q = 0; q < cnt; q++)
			{
				uint32		k = ref;

				if (ref & SIFT_ENT_ROUTE_MULTI)
				{
					sift_scope_bytes_read(s, over_off + (uint64) (off + q) * 4, 4, &k);
					if (k >= h.nhome_keys)
						goto all_keyless;
				}
				sift_scope_bytes_read(s, keys_off + (uint64) k * 8, 8, &(*keys)[(*nkeys)++]);
			}
		}
	}
	*nkeys = sift_i64_sort_unique(*keys, *nkeys);
	return;

all_keyless:
	*nkeys = *nkeyless = 0;
	for (uint32 i = 0; i < a->n; i++)
		(*keyless)[(*nkeyless)++] = a->members[i];
}

/*
 * The granules that may hold a row of the members: those of their keys (a granule holds a row of a member of a key only where the summary names it for the key), and for a member of no key every
 * granule whose member zone holds it. Only for an integer member, every row in the summary (no null filter) and the pairs kept with it.
 */
static bool
member_mask(Relation rel, SiftF2Store *store, const SiftPlanSnapshot *plan, const SiftScopeMeta *m, int ord, Snapshot snap, const void *arg, SiftScopeReadMask *mask)
{
	const SiftManifestRead mr = {.entries = plan->partitions,.n = plan->npartitions,.version = plan->manifest_version};
	SiftF2ScopeCfg cfg;
	int64	   *keys, *keyless;
	uint32		nkeys, nkeyless;

	sift_f2s_cfg(rel, store, ord, &cfg);
	if (m->member_keys.len == 0 || (m->hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_CODED_MEM)) || store->schema->cols[cfg.member_leaf].store != SIFT_COLS_INT ||
		!sift_f2s_deltas_clear(rel, store, ord, &mr))
		return false;
	members_keys(m, arg, &keys, &nkeys, &keyless, &nkeyless);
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
	return mask_worth(mask);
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
	r = build_router(rel, ord, snap, member_mask, &ask, mcxt);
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
route_part(const SiftScopeRouter *r, uint64 part_gen)
{
	uint32		lo = 0,
				hi = r->nparts;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (r->parts[mid].part_gen < part_gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < r->nparts && r->parts[lo].part_gen == part_gen ? &r->parts[lo] : NULL;
}

uint32
sift_scope_router_nparts(const SiftScopeRouter *r) { return r->parts_touched; }

bool
sift_scope_router_wants_part(const SiftScopeRouter *r, uint64 part_gen)
{
	const SiftScopeRoutePart *p = route_part(r, part_gen);

	return p == NULL || p->wanted;
}

bool
sift_scope_router_wants(const SiftScopeRouter *r, uint64 part_gen, uint32 granule)
{
	const SiftScopeRoutePart *p = route_part(r, part_gen);

	return p == NULL || granule >= p->ngranules || sift_rmask_want(&r->mask, p->base + granule);
}

static bool
sift_scope_router_wants_any(const SiftScopeReadMask *mask, const SiftScopeRoutePart *p, uint32 lo, uint32 hi)
{
	return hi > p->ngranules || sift_rmask_want_span(mask, p->base + lo, hi - lo);
}

int
sift_scope_router_filter_spans(const SiftScopeRouter *r, uint64 part_gen, uint32 spans[][2], int nspans)
{
	const SiftScopeRoutePart *p = route_part(r, part_gen);
	int			n = 0;

	if (p == NULL)
		return nspans;
	for (int i = 0; i < nspans; i++)
		if (sift_scope_router_wants_any(&r->mask, p, spans[i][0], spans[i][1]))
			spans[n][0] = spans[i][0], spans[n++][1] = spans[i][1];
	return n;
}

uint32
sift_scope_router_part_granules(const SiftScopeRouter *r, uint64 part_gen, uint32 ngranules, uint32 *out, uint32 max)
{
	const SiftScopeRoutePart *p = route_part(r, part_gen);
	uint32		n = 0;

	if (p == NULL || ngranules > p->ngranules)
		return UINT32_MAX;
	for (uint32 g = 0; g < ngranules;)
	{
		const uint32 pos = p->base + g;
		const uint32 offset = pos & 63;
		const uint32 bits = Min(ngranules - g, 64 - offset);
		uint64		word = (r->mask.want[pos >> 6] >> offset) & (bits == 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << bits) - 1);

		while (word != 0)
		{
			const uint32 bit = (uint32) pg_rightmost_one_pos64(word);

			if (n == max)
				return max + 1;
			out[n++] = g + bit;
			word &= word - 1;
		}
		g += bits;
	}
	return n;
}

bool
sift_scope_router_sparse(const SiftScopeRouter *r, uint64 part_gen, uint32 ngranules)
{
	const SiftScopeRoutePart *p = route_part(r, part_gen);
	uint32		n = Min(ngranules, 9);

	if (p != NULL && ngranules <= p->ngranules)
	{
		n = 0;
		for (uint32 g = p->base, end = g + ngranules; g < end && n <= 8;)
		{
			const uint32 offset = g & 63;
			const uint32 bits = Min(end - g, 64 - offset);

			n += sift_pc64((r->mask.want[g >> 6] >> offset) << (64 - bits));
			g += bits;
		}
	}
	return n <= 8;
}
