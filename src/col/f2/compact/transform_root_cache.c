/* check-memory: allow-allocs bounded per-backend TransformRoot cache under sift_cache budget */
/*
 * col/f2/compact/transform_root_cache.c - Per-backend budgeted cache of decoded
 * Format 2.3 SiftTransformRoot views, indexed by RelFileLocator with O(1) pinned LRU.
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#ifdef SIFT_TESTING
#include "access/relation.h"
#include "core/catname.h"
#include "utils/builtins.h"
#endif
#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/f2/compact/transform_log.h"
#include "col/f2/meta.h"

typedef struct TransformRootEntry
{
	RelFileLocator locator;
	uint64		scope_dir_gen;
	BlockNumber scope_dir_blk;
	SiftManifestScopeRef ref;
	SiftTransformRoot root;
	SiftTransformDirHdr dir_hdr;
	const SiftTransformDirEntry *dir;
	const SiftTransformOutEntry *out_idx;
	void	   *raw;
	uint64		raw_len;
	SiftExtent *root_ext;
	int			nroot_ext;
	MemoryContext cx;
	Size		bytes;
	uint64		used;
	int			pins;
	bool		retired;
	dlist_node	queue;
} TransformRootEntry;

typedef struct TransformRootHashEntry
{
	RelFileLocator locator;
	TransformRootEntry *entry;
} TransformRootHashEntry;

typedef struct TransformRootPin
{
	MemoryContextCallback cb;
	TransformRootEntry *entry;
} TransformRootPin;

static MemoryContext root_cache_cx;
static HTAB *root_htab;
static SiftPinLru root_lru;
static Size root_total_bytes;
static SiftCacheCounts root_cache_counts;
static bool root_cache_registered;

#ifdef SIFT_TESTING
uint64		sift_xform_test_root_reads;
uint64		sift_xform_test_root_hits;
uint64		sift_xform_test_root_writes;
uint64		sift_xform_test_full_sorts;
#endif

static void
retire_entry(TransformRootEntry *e)
{
	if (e == NULL || e->retired)
		return;
	dlist_delete(&e->queue);
	if (root_htab != NULL)
		hash_search(root_htab, &e->locator, HASH_REMOVE, NULL);
	root_total_bytes = root_total_bytes >= e->bytes ? root_total_bytes - e->bytes : 0;
	e->retired = true;
	if (e->pins == 0)
		sift_cache_delete_context(e->cx);
}

static uint64
root_cache_oldest(void *ctx pg_attribute_unused())
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, root_cache_oldest_visits, count));
	TransformRootEntry *e = root_cache_registered ? sift_lru_first(&root_lru, TransformRootEntry, queue) : NULL;

	return e != NULL ? e->used : UINT64_MAX;
}

static bool
root_cache_evict_one(void *ctx pg_attribute_unused())
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, root_cache_evict_one_visits, count));
	TransformRootEntry *e = root_cache_registered ? sift_lru_first(&root_lru, TransformRootEntry, queue) : NULL;

	if (e == NULL)
		return false;
	retire_entry(e);
	return true;
}

static Size
root_cache_bytes(void *ctx pg_attribute_unused())
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, root_cache_bytes_visits, count));
	return root_total_bytes;
}

static void
ensure_root_cache(void)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, ensure_root_cache_visits, count));
	if (root_cache_cx == NULL)
		root_cache_cx = sift_cache_create_context("sift cache transform root");
	if (root_htab == NULL)
	{
		HASHCTL		ctl = {
			.keysize = sizeof(RelFileLocator),
			.entrysize = sizeof(TransformRootHashEntry),
			.hcxt = root_cache_cx
		};

		dlist_init(&root_lru.eligible);
		dlist_init(&root_lru.held);
		root_htab = hash_create("sift transform root htab", 16, &ctl,
								HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	if (!root_cache_registered)
	{
		static const SiftCacheKind kind = {
			.name = "transform_root",
			.oldest = root_cache_oldest,
			.evict_one = root_cache_evict_one,
			.evict_all = NULL,
			.counts = &root_cache_counts,
			.bytes = root_cache_bytes,
			.ctx = NULL
		};

		sift_cache_register(&kind);
		root_cache_registered = true;
	}
}

static TransformRootEntry *
find_entry_by_locator(const RelFileLocator *locator)
{
	TransformRootHashEntry *he;

	if (root_htab == NULL)
		return NULL;
	he = hash_search(root_htab, locator, HASH_FIND, NULL);
	return he != NULL ? he->entry : NULL;
}

void
sift_transform_root_pin_release(void *cache_pin)
{
	TransformRootPin *pin = (TransformRootPin *) cache_pin;
	TransformRootEntry *e;

	if (pin == NULL || pin->entry == NULL)
		return;
	e = pin->entry;
	pin->entry = NULL;
	if (--e->pins == 0)
	{
		if (e->retired)
			sift_cache_delete_context(e->cx);
		else
		{
			e->used = sift_cache_tick();
			sift_lru_move(&root_lru, &e->queue, false);
		}
	}
}

static void
root_pin_cb(void *arg)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, root_pin_cb_visits, count));
	sift_transform_root_pin_release(arg);
}

static void
pin_root_entry(TransformRootEntry *e, SiftTransformRootView *out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, pin_root_entry_visits, count));
	TransformRootPin *pin = palloc_object(TransformRootPin);

	if (e->pins == 0 && !e->retired)
		sift_lru_move(&root_lru, &e->queue, true);
	e->pins++;
	e->used = sift_cache_tick();
	pin->entry = e;
	pin->cb.func = root_pin_cb;
	pin->cb.arg = pin;
	MemoryContextRegisterResetCallback(CurrentMemoryContext, &pin->cb);
	memset(out, 0, sizeof(*out));
	out->root = e->root;
	out->dir_hdr = e->dir_hdr;
	out->dir = e->dir;
	out->out_idx = e->out_idx;
	out->cache_pin = pin;
}

static void
copy_ext_if_wanted(const TransformRootEntry *e, SiftExtent **ext_out, int *next_out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, copy_ext_if_wanted_visits, count));
	if (ext_out == NULL || next_out == NULL)
		return;
	if (e->nroot_ext > 0 && e->root_ext != NULL)
	{
		*ext_out = palloc_array(SiftExtent, e->nroot_ext);
		memcpy(*ext_out, e->root_ext, (Size) e->nroot_ext * sizeof(SiftExtent));
		*next_out = e->nroot_ext;
	}
	else
	{
		*ext_out = NULL;
		*next_out = 0;
	}
}

bool
sift_transform_root_cache_lookup(Relation rel, const SiftColMetaPageData *meta,
								 SiftManifestScopeRef *ref_out, SiftTransformRootView *out,
								 SiftExtent **ext_out, int *next_out, bool *found_ref_out)
{
	SiftManifestScopeRef ref = {0};
	TransformRootEntry *e;

	if (found_ref_out != NULL)
		*found_ref_out = false;
	if (ext_out != NULL)
		*ext_out = NULL;
	if (next_out != NULL)
		*next_out = 0;
	if (meta->nscopes == 0 || !BlockNumberIsValid(meta->scope_dir_blk))
	{
		sift_transform_root_cache_invalidate(&rel->rd_locator);
		return false;
	}

	e = find_entry_by_locator(&rel->rd_locator);
	if (e != NULL && e->scope_dir_gen != 0 &&
		e->scope_dir_gen == meta->scope_dir_gen &&
		e->scope_dir_blk == meta->scope_dir_blk)
	{
		sift_cache_counted(&root_cache_counts, true);
#ifdef SIFT_TESTING
		sift_xform_test_root_hits++;
#endif
		if (found_ref_out != NULL)
			*found_ref_out = true;
		if (ref_out != NULL)
			*ref_out = e->ref;
		copy_ext_if_wanted(e, ext_out, next_out);
		pin_root_entry(e, out);
		return true;
	}

	if (!sift_transform_find_lineage_ref(rel, meta, &ref))
	{
		retire_entry(e);
		return false;
	}
	if (found_ref_out != NULL)
		*found_ref_out = true;
	if (ref_out != NULL)
		*ref_out = ref;

	if (e != NULL && e->ref.header_blk == ref.header_blk && e->ref.meta_gen == ref.meta_gen)
	{
		e->scope_dir_gen = meta->scope_dir_gen;
		e->scope_dir_blk = meta->scope_dir_blk;
		sift_cache_counted(&root_cache_counts, true);
#ifdef SIFT_TESTING
		sift_xform_test_root_hits++;
#endif
		copy_ext_if_wanted(e, ext_out, next_out);
		pin_root_entry(e, out);
		return true;
	}

	sift_cache_counted(&root_cache_counts, false);
	return false;
}

bool
sift_transform_root_cache_lookup_part(Relation rel, BlockNumber header_blk, uint64 meta_gen,
									  SiftTransformRootView *out)
{
	TransformRootEntry *e = find_entry_by_locator(&rel->rd_locator);

	if (e != NULL && e->ref.header_blk == header_blk && e->ref.meta_gen == meta_gen)
	{
		sift_cache_counted(&root_cache_counts, true);
#ifdef SIFT_TESTING
		sift_xform_test_root_hits++;
#endif
		pin_root_entry(e, out);
		return true;
	}
	return false;
}

bool
sift_transform_root_cache_install(Relation rel, uint64 scope_dir_gen, BlockNumber scope_dir_blk,
								  const SiftManifestScopeRef *ref, const void *raw, uint64 raw_len,
								  const SiftExtent *root_ext, int nroot_ext, SiftTransformRootView *pin_out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, root_cache_install_visits, count));
	MemoryContext cx;
	TransformRootEntry *e;
	SiftTransformRootView parsed = {0};
	void	   *copy;

	if (raw == NULL || raw_len < sizeof(SiftTransformRoot))
		return false;
	ensure_root_cache();
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache transform root entry");
	e = MemoryContextAllocZero(cx, sizeof(*e));
	copy = MemoryContextAlloc(cx, (Size) raw_len);
	memcpy(copy, raw, (Size) raw_len);
	if (!sift_transform_parse_root_bytes(rel, ref->meta_gen, copy, raw_len, &parsed))
	{
		sift_cache_delete_context(cx);
		return false;
	}
	e->locator = rel->rd_locator;
	e->scope_dir_gen = scope_dir_gen;
	e->scope_dir_blk = scope_dir_blk;
	e->ref = *ref;
	e->root = parsed.root;
	e->dir_hdr = parsed.dir_hdr;
	e->dir = parsed.dir;
	e->out_idx = parsed.out_idx;
	e->raw = copy;
	e->raw_len = raw_len;
	e->cx = cx;
	if (nroot_ext > 0 && root_ext != NULL)
	{
		e->root_ext = MemoryContextAlloc(cx, (Size) nroot_ext * sizeof(SiftExtent));
		memcpy(e->root_ext, root_ext, (Size) nroot_ext * sizeof(SiftExtent));
		e->nroot_ext = nroot_ext;
	}
	e->bytes = MemoryContextMemAllocated(cx, false);

	sift_cache_room(e->bytes);
	retire_entry(find_entry_by_locator(&rel->rd_locator));

	if (e->bytes <= sift_cache_limit_bytes())
	{
		bool		found = false;
		TransformRootHashEntry *he;

		sift_cache_adopt_in(cx, root_cache_cx);
		he = hash_search(root_htab, &e->locator, HASH_ENTER, &found);
		he->entry = e;
		e->used = sift_cache_tick();
		sift_lru_add(&root_lru, &e->queue, false);
		root_total_bytes += e->bytes;
		if (pin_out != NULL)
			pin_root_entry(e, pin_out);
		return true;
	}

	e->retired = true;
	if (pin_out != NULL)
	{
		sift_cache_adopt_in(cx, root_cache_cx);
		pin_root_entry(e, pin_out);
	}
	else
		sift_cache_delete_context(cx);
	return true;
}

void
sift_transform_root_cache_invalidate(const RelFileLocator *locator)
{
	retire_entry(find_entry_by_locator(locator));
}

void
sift_transform_root_cache_repoint(Relation rel, const SiftManifestScopeRef *old_ref,
								  const SiftManifestScopeRef *new_ref)
{
	TransformRootEntry *e = find_entry_by_locator(&rel->rd_locator);

	if (e == NULL)
		return;
	if (e->ref.header_blk == old_ref->header_blk && e->ref.meta_gen == old_ref->meta_gen)
	{
		e->ref = *new_ref;
		e->scope_dir_gen = 0;
		e->scope_dir_blk = InvalidBlockNumber;
		e->nroot_ext = 0;
	}
	else
		retire_entry(e);
}

bool
sift_transform_parse_root_bytes(Relation rel, uint64 gen, void *raw, uint64 len, SiftTransformRootView *out)
{
	const char *p = (const char *) raw;
	uint64		need;

	memset(out, 0, sizeof(*out));
	if (len < sizeof(SiftTransformRoot))
		return false;
	memcpy(&out->root, p, sizeof(out->root));
	if (out->root.magic != SIFT_TRANSFORM_ROOT_MAGIC)
		return false;
	if (out->root.version != SIFT_TRANSFORM_VERSION)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation log root has unsupported version %u.", out->root.version);
	if (len < sizeof(SiftTransformRoot) + sizeof(SiftTransformDirHdr))
		SIFT_SEG_CORRUPT(rel, gen, "The transformation log root is truncated.");
	memcpy(&out->dir_hdr, p + sizeof(SiftTransformRoot), sizeof(out->dir_hdr));
	need = sizeof(SiftTransformRoot) + sizeof(SiftTransformDirHdr) +
		(uint64) out->dir_hdr.ndir * sizeof(SiftTransformDirEntry) +
		(uint64) out->dir_hdr.nout_idx * sizeof(SiftTransformOutEntry);
	if (need != len)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation log root has invalid length.");
	p += sizeof(SiftTransformRoot) + sizeof(SiftTransformDirHdr);
	out->dir = out->dir_hdr.ndir > 0 ? (const SiftTransformDirEntry *) p : NULL;
	p += (uint64) out->dir_hdr.ndir * sizeof(SiftTransformDirEntry);
	out->out_idx = out->dir_hdr.nout_idx > 0 ? (const SiftTransformOutEntry *) p : NULL;
	out->backing = raw;
	return true;
}

bool
sift_transform_read_root(Relation rel, SiftTransformRootView *out)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftManifestScopeRef ref = {0};
	bool		found_ref = false;
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext part_cx;
	SiftPart   *part;
	SiftExtent *ext;
	int			next = 0;
	uint64		len = 0;
	void	   *raw;
	bool		ok;

	memset(out, 0, sizeof(*out));
	if (sift_transform_root_cache_lookup(rel, &meta, &ref, out, NULL, NULL, &found_ref))
		return true;
	if (!found_ref)
		return false;
	part_cx = sift_mem_allocset_create(caller, "sift transform root part");
	MemoryContextSwitchTo(part_cx);
	part = sift_part_open(rel, ref.header_blk, ref.meta_gen, 0);
	raw = sift_part_read_section(rel, part, SEC_TRANSFORM_EVENT, &len);
	ext = sift_part_blocks(part, &next);
	MemoryContextSwitchTo(caller);
#ifdef SIFT_TESTING
	sift_xform_test_root_reads++;
#endif
	ok = sift_transform_root_cache_install(rel, meta.scope_dir_gen, meta.scope_dir_blk, &ref, raw, len, ext, next, out);
	MemoryContextDelete(part_cx);
	return ok;
}

void
sift_transform_root_free(SiftTransformRootView *v)
{
	if (v == NULL)
		return;
	if (v->cache_pin != NULL)
		sift_transform_root_pin_release(v->cache_pin);
	if (v->backing != NULL)
		pfree(v->backing);
	memset(v, 0, sizeof(*v));
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_transform_log_stats);

Datum
sift_test_transform_log_stats(PG_FUNCTION_ARGS)
{
	Oid			relid = PG_ARGISNULL(0) ? InvalidOid : PG_GETARG_OID(0);
	bool		reset = !PG_ARGISNULL(1) && PG_GETARG_BOOL(1);
	uint64		r = sift_xform_test_root_reads;
	uint64		h = sift_xform_test_root_hits;
	uint64		w = sift_xform_test_root_writes;
	uint64		s = sift_xform_test_full_sorts;
	int64		ndir = -1;
	char	   *res;

	if (OidIsValid(relid))
	{
		Relation	rel = relation_open(sift_rel_must_exist(relid), AccessShareLock);
		SiftTransformRootView rv = {0};

		ndir = sift_transform_read_root(rel, &rv) ? (int64) rv.dir_hdr.ndir : 0;
		sift_transform_root_free(&rv);
		relation_close(rel, AccessShareLock);
		sift_xform_test_root_reads = r;
		sift_xform_test_root_hits = h;
	}
	if (reset)
		sift_xform_test_root_reads = sift_xform_test_root_hits =
			sift_xform_test_root_writes = sift_xform_test_full_sorts = 0;
	res = psprintf(UINT64_FORMAT "|" UINT64_FORMAT "|" UINT64_FORMAT "|" UINT64_FORMAT "|" INT64_FORMAT,
				   r, h, w, s, ndir);
	PG_RETURN_TEXT_P(cstring_to_text(res));
}
#endif
