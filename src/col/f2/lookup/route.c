/*
 * col/f2/lookup/route.c - index-wide reverse routing directory (SEC_LOOKUP_ROUTE)
 * mapping changed lookup entity & composite mapping keys to affected physical payloads.
 *
 * The directory is a short run of immutable leaves. A leaf routes the payloads it names, by
 * their payload generation, and those payloads never change. A publication writes one new leaf
 * for the live payloads no leaf names yet and carries the other leaves, so its cost follows the
 * changed payloads, not the index. It folds an older leaf into the new one only while that keeps
 * leaf sizes growing geometrically, or when most of the leaf names dead payloads.
 */
#include "postgres.h"

#include "port/pg_crc32c.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/f2/derived/ledger_dir.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/route.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/rdep.h"
#include "core/compat.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/spool.h"

#define SIFT_LOOKUP_ROUTE_CACHE_MAX 16

typedef struct RouteDirtyEntry
{
	SiftLookupDirtyKey key;
	bool		exact;
	uint8	   *bm;
} RouteDirtyEntry;

typedef struct RouteLeaf
{
	SiftLookupRouteHdr hdr;
	const uint64 *payload_gens;
	const char *rdep_data;
	uint32		bm_base;
} RouteLeaf;

struct SiftLookupRouteView
{
	MemoryContext cx;
	MemoryContext bm_cx;
	RouteLeaf  *leaves;
	uint32		nleaves;
	uint32		bm_bits;
	HTAB	   *cache;
	uint32		cache_count;
};

bool
sift_plan_budget_charge(SiftPlanBudget *budget, uint64 bytes)
{
	if (budget == NULL)
		return false;
	budget->spent += bytes;
	if ((budget->cap > 0 && budget->spent >= budget->cap) ||
		(sift_maint_step_active() && sift_maint_step_spent(sift_f2_step_budget())))
		budget->exhausted = true;
	return budget->exhausted;
}

static uint32
compute_view_hash(const SiftDerivedListHdr *h, const char *where)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, &h->fk_leaf, sizeof(h->fk_leaf));
	COMP_CRC32C(crc, &h->list_group1, sizeof(h->list_group1));
	COMP_CRC32C(crc, &h->bypass_leaf, sizeof(h->bypass_leaf));
	COMP_CRC32C(crc, &h->n_out, sizeof(h->n_out));
	COMP_CRC32C(crc, h->raw_key_leaf, sizeof(h->raw_key_leaf));
	COMP_CRC32C(crc, h->out_attnum, sizeof(h->out_attnum));
	COMP_CRC32C(crc, &h->entity_pk_attnum, sizeof(h->entity_pk_attnum));
	COMP_CRC32C(crc, &h->entity_attr_attnum, sizeof(h->entity_attr_attnum));
	COMP_CRC32C(crc, &h->lk_attr_attnum, sizeof(h->lk_attr_attnum));
	COMP_CRC32C(crc, h->lk_key_attnum, sizeof(h->lk_key_attnum));
	if (where != NULL)
		COMP_CRC32C(crc, where, strlen(where));
	FIN_CRC32C(crc);
	return crc;
}

static bool
route_hdr_matches_view(const SiftLookupRouteHdr *rh, const SiftDerivedListBuildView *view)
{
	const SiftDerivedListHdr *vh;
	uint64		spec64;

	if (view == NULL || view->snapshot == NULL)
		return false;
	vh = &view->header;
	spec64 = sift_kj_make_spec(vh->lk_attr_attnum, vh->lk_key_attnum[0], vh->lk_key_attnum[1]);
	return rh->spec64 == spec64 &&
		rh->entity_relid == vh->entity_relid &&
		rh->entity_jrnl_oid == vh->entity_jrnl_oid &&
		rh->lookup_relid == vh->lookup_relid &&
		rh->lookup_jrnl_oid == vh->lookup_jrnl_oid &&
		RelFileLocatorEquals(rh->entity_rel_loc, vh->entity_rel_loc) &&
		RelFileLocatorEquals(rh->entity_jrnl_loc, vh->entity_jrnl_loc) &&
		RelFileLocatorEquals(rh->lookup_rel_loc, vh->lookup_rel_loc) &&
		RelFileLocatorEquals(rh->lookup_jrnl_loc, vh->lookup_jrnl_loc) &&
		rh->view_hash == compute_view_hash(vh, view->where);
}

const char *
sift_lookup_route_validate_header(const void *sec, uint64 len)
{
	SiftLookupRouteHdr h;
	uint64		gens_end;

	if (sec == NULL || len < sizeof(h))
		return "the lookup routing directory header is truncated";
	memcpy(&h, sec, sizeof(h));
	if (h.magic != SIFT_LOOKUP_ROUTE_MAGIC || h.version != SIFT_LOOKUP_ROUTE_VERSION ||
		h.flags != 0 || h.payloads_off != sizeof(h))
		return "the lookup routing directory header has invalid fields";
	if ((uint64) h.npayloads > (len - h.payloads_off) / sizeof(uint64))
		return "the lookup routing payload table exceeds the section";
	gens_end = (uint64) h.payloads_off + (uint64) h.npayloads * sizeof(uint64);
	if (h.rdep_len > 0)
	{
		if (h.rdep_off < MAXALIGN(gens_end) || h.rdep_off > len || h.rdep_len > len - h.rdep_off)
			return "the lookup routing reverse postings lie outside the section";
		return sift_rdep_validate_header((const char *) sec + h.rdep_off, h.rdep_len);
	}
	if (h.rdep_off != 0 || gens_end > len)
		return "the lookup routing directory offsets are invalid";
	return NULL;
}

const char *
sift_lookup_route_validate(const void *sec, uint64 len)
{
	SiftLookupRouteHdr h;
	const uint64 *gens;
	const char *err = sift_lookup_route_validate_header(sec, len);

	if (err != NULL)
		return err;
	memcpy(&h, sec, sizeof(h));
	gens = (const uint64 *) ((const char *) sec + h.payloads_off);
	for (uint32 i = 1; i < h.npayloads; i++)
		if (gens[i] <= gens[i - 1])
			return "the lookup routing payload table is not strictly sorted";
	if (h.rdep_len > 0)
		return sift_rdep_validate((const char *) sec + h.rdep_off, h.rdep_len);
	return NULL;
}

static int
route_first(const SiftDerivedLedger *ledger)
{
	return sift_derived_lower(ledger, SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN);
}

static int
route_count(const SiftDerivedLedger *ledger, int first)
{
	SiftDerivedRecord item;
	int			n = 0;

	while (first + n < ledger->n && sift_lookup_route_gen(sift_derived_get(ledger, first + n, &item)->link.src_gen))
		n++;
	return n;
}

static bool
route_leaf_open(Relation index, const SiftDerivedRecord *rec, const SiftDerivedListBuildView *view,
				SiftPlanBudget *budget, RouteLeaf *leaf)
{
	SiftPart   *part;
	const SiftSecDirEntry *sec;
	uint64		len;
	const char *data;

	if (rec->link.derived_gen == 0)
		return false;
	part = sift_part_open_desc(index, &rec->part, SIFT_DERIVED_PART_ID);
	sec = sift_part_section(part, SEC_LOOKUP_ROUTE);
	if (sec == NULL)
		return false;
	len = sift_part_section_length(index, part, sec);
	data = (const char *) sift_part_view_section(index, part, sec);
	(void) sift_plan_budget_charge(budget, len);
	if (sift_lookup_route_validate_header(data, len) != NULL)
		return false;
	memcpy(&leaf->hdr, data, sizeof(leaf->hdr));
	if (!route_hdr_matches_view(&leaf->hdr, view))
		return false;
	leaf->payload_gens = (const uint64 *) (data + leaf->hdr.payloads_off);
	leaf->rdep_data = leaf->hdr.rdep_len > 0 ? data + leaf->hdr.rdep_off : NULL;
	return true;
}

SiftLookupRouteView *
sift_lookup_route_open(Relation index, const SiftDerivedLedger *ledger,
					   const SiftDerivedListBuildView *view,
					   MemoryContext parent_cx, SiftPlanBudget *budget)
{
	SiftDerivedRecord item;
	MemoryContext cx, saved;
	SiftLookupRouteView *rv;
	int			first, n;

	if (ledger == NULL || view == NULL || view->snapshot == NULL)
		return NULL;
	first = route_first(ledger);
	n = route_count(ledger, first);
	if (n == 0)
		return NULL;
	cx = sift_mem_allocset_create(parent_cx, "sift lookup route view");
	saved = MemoryContextSwitchTo(cx);
	rv = palloc0_object(SiftLookupRouteView);
	rv->cx = cx;
	rv->leaves = palloc0_array(RouteLeaf, n);
	for (int i = 0; i < n; i++)
	{
		RouteLeaf  *leaf = &rv->leaves[i];

		if (!route_leaf_open(index, sift_derived_get(ledger, first + i, &item), view, budget, leaf))
		{
			MemoryContextSwitchTo(saved);
			MemoryContextDelete(cx);
			return NULL;
		}
		leaf->bm_base = rv->bm_bits;
		rv->bm_bits += TYPEALIGN(8, leaf->hdr.npayloads);
	}
	rv->nleaves = (uint32) n;
	rv->bm_cx = sift_mem_allocset_create(cx, "sift lookup route bitmaps");
	MemoryContextSwitchTo(saved);
	return rv;
}

void
sift_lookup_route_close(SiftLookupRouteView *rv)
{
	if (rv != NULL)
		MemoryContextDelete(rv->cx);
}

static void
route_leaf_mark(const RouteLeaf *leaf, const SiftLookupDirtyView *dirty, uint8 *bm, SiftPlanBudget *budget)
{
	SiftRdepBmCtx ctx = {.bm = bm + leaf->bm_base / 8, .limit = leaf->hdr.npayloads};

	if (leaf->rdep_data == NULL)
		return;
	(void) sift_rdep_lookup_i64(leaf->rdep_data, leaf->hdr.rdep_len, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0,
								sift_rdep_mark_bm, &ctx);
	if (!dirty->entity_unchanged)
		for (uint32 i = 0; i < dirty->entity_ids.n; i++)
			(void) sift_rdep_lookup_i64(leaf->rdep_data, leaf->hdr.rdep_len, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
										leaf->hdr.spec64, dirty->entity_ids.keys[i], sift_rdep_mark_bm, &ctx);
	if (!dirty->lookup_unchanged)
		for (uint32 i = 0; i < dirty->map_hashes.n; i++)
			(void) sift_rdep_lookup_hash(leaf->rdep_data, leaf->hdr.rdep_len, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
										 leaf->hdr.spec64, (uint64) dirty->map_hashes.keys[i], NULL, 0,
										 sift_rdep_mark_bm, &ctx);
	(void) sift_plan_budget_charge(budget, (uint64) (dirty->entity_ids.n + dirty->map_hashes.n) * 64 +
								   (uint64) ctx.nset * 4);
}

const uint8 *
sift_lookup_route_affected(SiftLookupRouteView *rv, const SiftLookupDirtyView *dirty,
						   SiftPlanBudget *budget, bool *exact_out)
{
	RouteDirtyEntry *entry;
	bool		found = false;
	MemoryContext saved;

	*exact_out = false;
	if (rv == NULL || dirty == NULL)
		return NULL;
	if (rv->cache != NULL)
	{
		entry = hash_search(rv->cache, &dirty->key, HASH_FIND, &found);
		if (found)
		{
			*exact_out = entry->exact;
			return entry->bm;
		}
	}
	if (rv->cache != NULL && rv->cache_count >= SIFT_LOOKUP_ROUTE_CACHE_MAX)
	{
		MemoryContextReset(rv->bm_cx);
		rv->cache = NULL;
		rv->cache_count = 0;
	}
	if (rv->cache == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(SiftLookupDirtyKey), .entrysize = sizeof(RouteDirtyEntry), .hcxt = rv->bm_cx};

		rv->cache = hash_create("sift lookup route cache", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	saved = MemoryContextSwitchTo(rv->bm_cx);
	entry = hash_search(rv->cache, &dirty->key, HASH_ENTER, &found);
	entry->exact = (dirty->entity_unchanged || (dirty->entity_exact && !dirty->entity_unkeyed_add)) &&
		(dirty->lookup_unchanged || dirty->lookup_exact);
	entry->bm = NULL;
	rv->cache_count++;
	if (entry->exact)
	{
		entry->bm = palloc0(rv->bm_bits / 8 + 1);
		for (uint32 l = 0; l < rv->nleaves; l++)
			route_leaf_mark(&rv->leaves[l], dirty, entry->bm, budget);
	}
	MemoryContextSwitchTo(saved);
	*exact_out = entry->exact;
	return entry->bm;
}

static int
route_find_payload(const uint64 *gens, uint32 n, uint64 payload_id)
{
	uint32		lo = 0;
	uint32		hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (gens[mid] < payload_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	return (lo < n && gens[lo] == payload_id) ? (int) lo : -1;
}

bool
sift_lookup_route_payload_clean(const SiftLookupRouteView *rv, const uint8 *affected_bm, uint64 payload_id)
{
	if (rv == NULL || affected_bm == NULL || payload_id == 0)
		return false;
	for (uint32 l = 0; l < rv->nleaves; l++)
	{
		const RouteLeaf *leaf = &rv->leaves[l];
		const int	idx = route_find_payload(leaf->payload_gens, leaf->hdr.npayloads, payload_id);

		if (idx >= 0)
		{
			const uint32 bit = leaf->bm_base + (uint32) idx;

			return (affected_bm[bit >> 3] & (1U << (bit & 7))) == 0;
		}
	}
	return false;
}

typedef struct LivePayload
{
	uint64		derived_gen;
	SiftPartDesc part;
} LivePayload;

static int
live_payload_cmp(const void *a, const void *b)
{
	uint64		x = ((const LivePayload *) a)->derived_gen;
	uint64		y = ((const LivePayload *) b)->derived_gen;

	return x < y ? -1 : x > y ? 1 : 0;
}

typedef struct RouteLive
{
	LivePayload *payloads;
	uint64	   *gens;
	int32	   *owner;
	int32	   *ordinal;
	uint32		n;
} RouteLive;

typedef struct PriorLeaf
{
	SiftDerivedRecord rec;
	RouteLeaf	leaf;
	uint32		live;
	bool		fold;
} PriorLeaf;

typedef struct RouteRemapCtx
{
	SiftRdepBuilder *rb;
	const int32 *old_to_new;
	uint32		prev_n;
} RouteRemapCtx;

static void
route_remap_cb(void *arg, uint8 domain, uint64 binding_id, uint64 key_hash, uint32 old_pidx)
{
	RouteRemapCtx *c = (RouteRemapCtx *) arg;

	if (old_pidx < c->prev_n && c->old_to_new[old_pidx] >= 0)
		sift_rdep_add_hash(c->rb, domain, binding_id, key_hash, (uint32) c->old_to_new[old_pidx]);
}

typedef struct RouteAddKeyCtx
{
	SiftRdepBuilder *rb;
	uint32		pidx;
} RouteAddKeyCtx;

static void
route_add_key_cb(void *arg, uint8 domain, uint64 binding_id, uint64 key_hash)
{
	RouteAddKeyCtx *c = (RouteAddKeyCtx *) arg;

	sift_rdep_add_hash(c->rb, domain, binding_id, key_hash, c->pidx);
}

static void
append_route_record(SiftDerivedBuild *build, const SiftDerivedRecord *rec, bool carried)
{
	SiftSpool  *sp = build->ledger.output != NULL ? build->ledger.output->records : NULL;

	if (sp != NULL && sift_spool_spilled(sp))
		sift_spool_seek(sp, sift_spool_len(sp));
	if (carried)
		sift_derived_append_carried(build, rec);
	else
		sift_derived_append(build, rec);
	if (sp != NULL)
		sift_spool_rewind(sp);
}

static void
carry_route(const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	SiftDerivedRecord item;
	int			first, n;

	if (previous == NULL)
		return;
	first = route_first(previous);
	n = route_count(previous, first);
	for (int i = 0; i < n; i++)
		append_route_record(build, sift_derived_get(previous, first + i, &item), true);
}

static bool
collect_live(const SiftDerivedLedger *current, uint64 budget, RouteLive *live)
{
	SiftDerivedRecord item;
	uint32		n = 0, w = 0;

	if ((uint64) current->n > Max(budget / sizeof(LivePayload), (uint64) 4096))
		return false;
	live->payloads = palloc_array(LivePayload, (Size) current->n);
	for (int i = 0; i < current->n; i++)
	{
		const SiftDerivedRecord *r = sift_derived_get(current, i, &item);

		if (sift_derived_is_synthetic_gen(r->link.src_gen) || r->link.derived_gen == 0)
			continue;
		live->payloads[n].derived_gen = r->link.derived_gen;
		live->payloads[n].part = r->part;
		n++;
	}
	qsort(live->payloads, n, sizeof(LivePayload), live_payload_cmp);
	for (uint32 i = 0; i < n; i++)
		if (w == 0 || live->payloads[i].derived_gen != live->payloads[w - 1].derived_gen)
			live->payloads[w++] = live->payloads[i];
	live->n = w;
	live->gens = palloc_array(uint64, Max(w, 1));
	live->owner = palloc_array(int32, Max(w, 1));
	live->ordinal = palloc_array(int32, Max(w, 1));
	for (uint32 i = 0; i < w; i++)
	{
		live->gens[i] = live->payloads[i].derived_gen;
		live->owner[i] = -1;
		live->ordinal[i] = -1;
	}
	return w > 0;
}

static PriorLeaf *
open_prior_leaves(Relation index, const SiftDerivedLedger *previous, const SiftDerivedListBuildView *view,
				  RouteLive *live, uint32 *nprior)
{
	SiftDerivedRecord item;
	PriorLeaf  *prior;
	int			first, n;

	*nprior = 0;
	if (previous == NULL)
		return NULL;
	first = route_first(previous);
	n = route_count(previous, first);
	prior = palloc0_array(PriorLeaf, Max(n, 1));
	for (int i = 0; i < n; i++)
	{
		PriorLeaf  *p = &prior[*nprior];

		p->rec = *sift_derived_get(previous, first + i, &item);
		if (!route_leaf_open(index, &p->rec, view, NULL, &p->leaf))
			continue;
		for (uint32 j = 0; j < p->leaf.hdr.npayloads; j++)
		{
			const int	ni = route_find_payload(live->gens, live->n, p->leaf.payload_gens[j]);

			if (ni >= 0 && live->owner[ni] < 0)
			{
				live->owner[ni] = (int32) *nprior;
				p->live++;
			}
		}
		(*nprior)++;
	}
	return prior;
}

static uint32
plan_folds(PriorLeaf *prior, uint32 nprior, const RouteLive *live)
{
	uint32		size = 0, kept = 0;

	for (uint32 i = 0; i < live->n; i++)
		size += live->owner[i] < 0;
	for (uint32 i = 0; i < nprior; i++)
		if (prior[i].live == 0 || prior[i].live * 2 < prior[i].leaf.hdr.npayloads)
		{
			prior[i].fold = true;
			size += prior[i].live;
		}
	for (uint32 i = nprior; i-- > 0 && size > 0;)
	{
		if (prior[i].fold)
			continue;
		if (prior[i].live > 2 * size)
			break;
		prior[i].fold = true;
		size += prior[i].live;
	}
	for (uint32 i = 0; i < nprior; i++)
		kept += !prior[i].fold;
	for (uint32 i = nprior; i-- > 0 && kept + (size > 0) > SIFT_LOOKUP_ROUTE_MAX_LEAVES;)
		if (!prior[i].fold)
		{
			prior[i].fold = true;
			size += prior[i].live;
			kept--;
		}
	return size;
}

static void
add_fresh_payload(Relation index, SiftRdepBuilder *rb, const LivePayload *payload, uint64 spec64, uint32 pidx)
{
	SiftPart   *part = sift_part_open_desc(index, &payload->part, SIFT_DERIVED_PART_ID);
	const SiftSecDirEntry *deps_sec = sift_part_section(part, SEC_LOOKUP_DEPS);
	uint64		dlen;
	const char *ddata;
	SiftLookupDepsHdr dh;

	if (deps_sec == NULL)
	{
		sift_rdep_add_i64(rb, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, pidx);
		return;
	}
	dlen = sift_part_section_length(index, part, deps_sec);
	ddata = (const char *) sift_part_view_section(index, part, deps_sec);
	if (sift_deps_sec_validate_header(ddata, dlen, part->hdr.ngranules, spec64) != NULL)
	{
		sift_rdep_add_i64(rb, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, pidx);
		return;
	}
	memcpy(&dh, ddata, sizeof(dh));
	if ((dh.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0)
		return;
	if ((dh.flags & SIFT_LDEP_HDR_HAS_RDEP) != 0)
	{
		uint64		rdep_off = MAXALIGN((uint64) dh.directory_off +
										(uint64) part->hdr.ngranules * sizeof(SiftLookupDepsSlot) +
										dh.data_bytes);
		RouteAddKeyCtx kctx = {.rb = rb, .pidx = pidx};

		if (rdep_off < dlen)
			sift_rdep_for_each_key(ddata + rdep_off, dlen - rdep_off, route_add_key_cb, &kctx);
		return;
	}
	sift_rdep_add_i64(rb, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, pidx);
}

static void
fold_prior_leaf(SiftRdepBuilder *rb, const PriorLeaf *p, int32 self, const RouteLive *live)
{
	int32	   *old_to_new = palloc_array(int32, Max(p->leaf.hdr.npayloads, 1));
	RouteRemapCtx rctx = {.rb = rb, .old_to_new = old_to_new, .prev_n = p->leaf.hdr.npayloads};

	for (uint32 j = 0; j < p->leaf.hdr.npayloads; j++)
	{
		const int	ni = route_find_payload(live->gens, live->n, p->leaf.payload_gens[j]);

		old_to_new[j] = ni >= 0 && live->owner[ni] == self ? live->ordinal[ni] : -1;
	}
	if (p->leaf.rdep_data != NULL)
		sift_rdep_for_each(p->leaf.rdep_data, p->leaf.hdr.rdep_len, route_remap_cb, &rctx);
	pfree(old_to_new);
}

static bool
write_leaf(Relation index, SiftDerivedBuild *build, const SiftDerivedListBuildView *view,
		   const PriorLeaf *prior, uint32 nprior, RouteLive *live, uint32 size, SiftDerivedRecord *rec)
{
	const uint64 spec64 = sift_kj_make_spec(view->header.lk_attr_attnum, view->header.lk_key_attnum[0],
											view->header.lk_key_attnum[1]);
	MemoryContext payload_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup route payload");
	MemoryContext cx = CurrentMemoryContext;
	SiftRdepBuilder rb;
	uint64	   *gens = palloc_array(uint64, size);
	uint32		n = 0;
	void	   *rdep_buf = NULL;
	uint64		rdep_len = 0;

	for (uint32 i = 0; i < live->n; i++)
		if (live->owner[i] < 0 || prior[live->owner[i]].fold)
		{
			live->ordinal[i] = (int32) n;
			gens[n++] = live->gens[i];
		}
	Assert(n == size);
	sift_rdep_builder_init(&rb, cx, Min(Max(build->budget / 2, UINT64CONST(256) * 1024), UINT64CONST(16) * 1024 * 1024));
	for (uint32 i = 0; i < nprior && !rb.overflow; i++)
		if (prior[i].fold && prior[i].live > 0)
			fold_prior_leaf(&rb, &prior[i], (int32) i, live);
	for (uint32 i = 0; i < live->n && !rb.overflow; i++)
	{
		if (live->owner[i] >= 0)
			continue;
		MemoryContextSwitchTo(payload_cx);
		add_fresh_payload(index, &rb, &live->payloads[i], spec64, (uint32) live->ordinal[i]);
		MemoryContextSwitchTo(cx);
		MemoryContextReset(payload_cx);
	}
	if (!rb.overflow)
		rdep_buf = sift_rdep_builder_finish(&rb, n, &rdep_len);
	if (rb.overflow || (rdep_len > 0 && rdep_buf == NULL))
		return false;
	{
		uint64		gens_end = sizeof(SiftLookupRouteHdr) + (uint64) n * sizeof(uint64);
		uint64		rdep_off = rdep_len > 0 ? MAXALIGN(gens_end) : 0;
		uint64		total_len = rdep_len > 0 ? rdep_off + rdep_len : gens_end;
		char	   *sec_buf = palloc0(total_len);
		SiftSecInput sec = {.tag = SEC_LOOKUP_ROUTE, .data = sec_buf, .len = total_len};
		SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = 1, .ncols = 1,
			.nrows = 0, .ngranules = 1, .sections = &sec, .nsections = 1,
			.inline_extent_cap = -1, .compress_sections = true};

		*(SiftLookupRouteHdr *) sec_buf = (SiftLookupRouteHdr) {
			.magic = SIFT_LOOKUP_ROUTE_MAGIC,
			.version = SIFT_LOOKUP_ROUTE_VERSION,
			.flags = 0,
			.npayloads = n,
			.payloads_off = sizeof(SiftLookupRouteHdr),
			.rdep_off = (uint32) rdep_off,
			.rdep_len = (uint32) rdep_len,
			.spec64 = spec64,
			.entity_relid = view->header.entity_relid,
			.entity_jrnl_oid = view->header.entity_jrnl_oid,
			.lookup_relid = view->header.lookup_relid,
			.lookup_jrnl_oid = view->header.lookup_jrnl_oid,
			.entity_rel_loc = view->header.entity_rel_loc,
			.entity_jrnl_loc = view->header.entity_jrnl_loc,
			.lookup_rel_loc = view->header.lookup_rel_loc,
			.lookup_jrnl_loc = view->header.lookup_jrnl_loc,
			.view_hash = compute_view_hash(&view->header, view->where)
		};
		memcpy(sec_buf + sizeof(SiftLookupRouteHdr), gens, (Size) n * sizeof(uint64));
		if (rdep_len > 0)
			memcpy(sec_buf + rdep_off, rdep_buf, rdep_len);
		*rec = (SiftDerivedRecord) {0};
		in.part_gen = rec->link.derived_gen = sift_manifest_new_gen(index, 1);
		rec->part = sift_part_write(index, &in);
		sift_uncommitted_guard_track_part(&build->guard, &rec->part, SIFT_DERIVED_PART_ID);
		sift_lookup_deps_note_written(index, true);
	}
	return true;
}

static void
publish_leaves(SiftDerivedBuild *build, PriorLeaf *prior, uint32 nprior, const SiftDerivedRecord *fresh)
{
	uint32		total = fresh != NULL;
	uint64		src_gen;

	for (uint32 i = 0; i < nprior; i++)
		total += !prior[i].fold;
	src_gen = SIFT_LOOKUP_ROUTE_SRC_GEN - total;
	for (uint32 i = 0; i < nprior; i++)
		if (!prior[i].fold)
		{
			prior[i].rec.link.src_gen = ++src_gen;
			append_route_record(build, &prior[i].rec, true);
		}
	if (fresh != NULL)
	{
		SiftDerivedRecord rec = *fresh;

		rec.link.src_gen = ++src_gen;
		append_route_record(build, &rec, false);
	}
}

void
sift_lookup_route_finish(Relation index, const SiftPreaggIndexSpec *spec,
						 const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	SiftDerivedLedger *current = &build->ledger;
	SiftSpool  *sp = current->output != NULL ? current->output->records : NULL;
	const SiftDerivedListBuildView *view = build->lookup_view;
	MemoryContext cx, saved;
	RouteLive	live = {0};
	PriorLeaf  *prior;
	uint32		nprior, size;
	SiftDerivedRecord fresh;
	bool		found;

	if (spec == NULL || spec->lookup.decl == NULL || current->n == 0 ||
		sift_meta_resolve_minor(index) < SIFT_F2_FMT_2_4 || !sift_f24_ext_write_allowed())
		return;
	if (build->partial_step)
	{
		carry_route(previous, build);
		return;
	}
	if (view == NULL || view->snapshot == NULL)
		return;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup route build");
	saved = MemoryContextSwitchTo(cx);
	if (sp != NULL)
		sift_spool_rewind(sp);
	found = collect_live(current, build->budget, &live);
	if (sp != NULL)
		sift_spool_rewind(sp);
	if (found)
	{
		prior = open_prior_leaves(index, previous, view, &live, &nprior);
		size = plan_folds(prior, nprior, &live);
		if (size > 0 && write_leaf(index, build, view, prior, nprior, &live, size, &fresh))
			publish_leaves(build, prior, nprior, &fresh);
		else
		{
			for (uint32 i = 0; size > 0 && i < nprior; i++)
				prior[i].fold = false;
			publish_leaves(build, prior, nprior, NULL);
		}
	}
	MemoryContextSwitchTo(saved);
	MemoryContextDelete(cx);
}
