/*
 * col/f2/lookup/route.c - index-wide reverse routing directory (SEC_LOOKUP_ROUTE)
 * mapping changed lookup entity & composite mapping keys to affected physical payloads.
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

struct SiftLookupRouteView
{
	MemoryContext cx;
	MemoryContext bm_cx;
	SiftPart   *part;
	SiftLookupRouteHdr hdr;
	const uint64 *payload_gens;
	const char *rdep_data;
	uint64		rdep_len;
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

SiftLookupRouteView *
sift_lookup_route_open(Relation index, const SiftDerivedLedger *ledger,
					   const SiftDerivedListBuildView *view,
					   MemoryContext parent_cx, SiftPlanBudget *budget)
{
	const SiftDerivedRecord *rec;
	MemoryContext cx, saved;
	SiftLookupRouteView *rv;
	SiftPart   *part;
	const SiftSecDirEntry *sec;
	uint64		slen;
	const char *sdata;
	SiftLookupRouteHdr hdr;

	if (ledger == NULL || view == NULL || view->snapshot == NULL)
		return NULL;
	rec = sift_derived_record(ledger, SIFT_LOOKUP_ROUTE_SRC_GEN);
	if (rec == NULL || rec->link.derived_gen == 0)
		return NULL;
	cx = sift_mem_allocset_create(parent_cx, "sift lookup route view");
	saved = MemoryContextSwitchTo(cx);
	part = sift_part_open_desc(index, &rec->part, SIFT_DERIVED_PART_ID);
	sec = sift_part_section(part, SEC_LOOKUP_ROUTE);
	if (sec == NULL)
	{
		MemoryContextSwitchTo(saved);
		MemoryContextDelete(cx);
		return NULL;
	}
	slen = sift_part_section_length(index, part, sec);
	sdata = (const char *) sift_part_view_section(index, part, sec);
	(void) sift_plan_budget_charge(budget, slen);
	if (sift_lookup_route_validate_header(sdata, slen) != NULL)
	{
		MemoryContextSwitchTo(saved);
		MemoryContextDelete(cx);
		return NULL;
	}
	memcpy(&hdr, sdata, sizeof(hdr));
	if (!route_hdr_matches_view(&hdr, view))
	{
		MemoryContextSwitchTo(saved);
		MemoryContextDelete(cx);
		return NULL;
	}
	rv = palloc0_object(SiftLookupRouteView);
	rv->cx = cx;
	rv->bm_cx = sift_mem_allocset_create(cx, "sift lookup route bitmaps");
	rv->part = part;
	rv->hdr = hdr;
	rv->payload_gens = (const uint64 *) (sdata + hdr.payloads_off);
	if (hdr.rdep_len > 0)
	{
		rv->rdep_data = sdata + hdr.rdep_off;
		rv->rdep_len = hdr.rdep_len;
	}
	MemoryContextSwitchTo(saved);
	return rv;
}

void
sift_lookup_route_close(SiftLookupRouteView *rv)
{
	if (rv != NULL)
		MemoryContextDelete(rv->cx);
}

const uint8 *
sift_lookup_route_affected(SiftLookupRouteView *rv, const SiftLookupDirtyView *dirty,
						   SiftPlanBudget *budget, bool *exact_out)
{
	RouteDirtyEntry *entry;
	bool		found = false;
	MemoryContext saved;
	SiftRdepBmCtx ctx;
	bool		exact;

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
	exact = (dirty->entity_unchanged || (dirty->entity_exact && !dirty->entity_unkeyed_add)) &&
		(dirty->lookup_unchanged || dirty->lookup_exact);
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
	entry->exact = exact;
	entry->bm = NULL;
	rv->cache_count++;
	if (exact)
	{
		ctx = (SiftRdepBmCtx) {
			.bm = palloc0((rv->hdr.npayloads + 7) / 8 + 1),
			.limit = rv->hdr.npayloads,
			.nset = 0
		};
		if (rv->rdep_data != NULL)
		{
			(void) sift_rdep_lookup_i64(rv->rdep_data, rv->rdep_len,
										SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0,
										sift_rdep_mark_bm, &ctx);
			if (!dirty->entity_unchanged)
			{
				for (uint32 i = 0; i < dirty->entity_ids.n; i++)
					(void) sift_rdep_lookup_i64(rv->rdep_data, rv->rdep_len,
												SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, rv->hdr.spec64,
												dirty->entity_ids.keys[i], sift_rdep_mark_bm, &ctx);
			}
			if (!dirty->lookup_unchanged)
			{
				for (uint32 i = 0; i < dirty->map_hashes.n; i++)
					(void) sift_rdep_lookup_hash(rv->rdep_data, rv->rdep_len,
												 SIFT_RDEP_DOMAIN_LOOKUP_MAP, rv->hdr.spec64,
												 (uint64) dirty->map_hashes.keys[i], NULL, 0,
												 sift_rdep_mark_bm, &ctx);
			}
			(void) sift_plan_budget_charge(budget,
										   (uint64) (dirty->entity_ids.n + dirty->map_hashes.n) * 64 +
										   (uint64) ctx.nset * 4);
		}
		entry->bm = ctx.bm;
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
	int			idx;

	if (rv == NULL || affected_bm == NULL || payload_id == 0)
		return false;
	idx = route_find_payload(rv->payload_gens, rv->hdr.npayloads, payload_id);
	if (idx < 0)
		return false;
	return (affected_bm[idx >> 3] & (1U << (idx & 7))) == 0;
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

void
sift_lookup_route_finish(Relation index, const SiftPreaggIndexSpec *spec,
						 const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	SiftDerivedLedger *current = &build->ledger;
	const SiftDerivedRecord *prev_route;
	MemoryContext cx, payload_cx, saved;
	LivePayload *live;
	uint32		nlive = 0;
	SiftDerivedRecord item;
	SiftSpool  *sp = current->output != NULL ? current->output->records : NULL;
	const SiftDerivedListBuildView *view = build->lookup_view;
	SiftRdepBuilder rb;
	bool	   *covered;
	uint64		spec64;
	void	   *rdep_buf = NULL;
	uint64		rdep_len = 0;

	if (spec == NULL || spec->lookup.decl == NULL || current->n == 0 ||
		sift_meta_resolve_minor(index) < SIFT_F2_FMT_2_4 || !sift_f24_ext_write_allowed())
		return;
	prev_route = previous != NULL ? sift_derived_record(previous, SIFT_LOOKUP_ROUTE_SRC_GEN) : NULL;
	if (build->partial_step)
	{
		if (prev_route != NULL)
			append_route_record(build, prev_route, true);
		return;
	}
	if (view == NULL || view->snapshot == NULL)
		return;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup route build");
	payload_cx = sift_mem_allocset_create(cx, "sift lookup route payload");
	saved = MemoryContextSwitchTo(cx);
	if (sp != NULL)
		sift_spool_rewind(sp);
	if ((uint64) current->n > Max(build->budget / sizeof(LivePayload), (uint64) 4096))
	{
		MemoryContextSwitchTo(saved);
		MemoryContextDelete(cx);
		return;
	}
	live = palloc_array(LivePayload, (Size) current->n);
	for (int i = 0; i < current->n; i++)
	{
		const SiftDerivedRecord *r = sift_derived_get(current, i, &item);

		if (sift_derived_is_synthetic_gen(r->link.src_gen) || r->link.derived_gen == 0)
			continue;
		live[nlive].derived_gen = r->link.derived_gen;
		live[nlive].part = r->part;
		nlive++;
	}
	if (sp != NULL)
		sift_spool_rewind(sp);
	if (nlive == 0)
	{
		MemoryContextSwitchTo(saved);
		MemoryContextDelete(cx);
		return;
	}
	qsort(live, nlive, sizeof(*live), live_payload_cmp);
	{
		uint32		w = 0;

		for (uint32 i = 0; i < nlive; i++)
			if (w == 0 || live[i].derived_gen != live[w - 1].derived_gen)
				live[w++] = live[i];
		nlive = w;
	}
	spec64 = sift_kj_make_spec(view->header.lk_attr_attnum,
							   view->header.lk_key_attnum[0],
							   view->header.lk_key_attnum[1]);
	covered = palloc0_array(bool, nlive);
	sift_rdep_builder_init(&rb, cx,
						   Min(Max(build->budget / 2, UINT64CONST(256) * 1024),
							   UINT64CONST(16) * 1024 * 1024));
	if (prev_route != NULL && prev_route->link.derived_gen != 0)
	{
		MemoryContext prev_cx = sift_mem_allocset_create(cx, "sift lookup route prev");
		MemoryContext old_cx = MemoryContextSwitchTo(prev_cx);
		SiftPart   *ppart = sift_part_open_desc(index, &prev_route->part, SIFT_DERIVED_PART_ID);
		const SiftSecDirEntry *psec = sift_part_section(ppart, SEC_LOOKUP_ROUTE);

		if (psec != NULL)
		{
			const uint64 plen = sift_part_section_length(index, ppart, psec);
			const char *pdata = (const char *) sift_part_view_section(index, ppart, psec);
			SiftLookupRouteHdr phdr;

			if (sift_lookup_route_validate_header(pdata, plen) == NULL)
			{
				memcpy(&phdr, pdata, sizeof(phdr));
				if (route_hdr_matches_view(&phdr, view))
				{
					const uint64 *pgens = (const uint64 *) (pdata + phdr.payloads_off);
					bool		same = (phdr.npayloads == nlive);

					for (uint32 i = 0; same && i < nlive; i++)
						if (pgens[i] != live[i].derived_gen)
							same = false;
					if (same)
					{
						MemoryContextSwitchTo(old_cx);
						MemoryContextDelete(prev_cx);
						MemoryContextSwitchTo(saved);
						MemoryContextDelete(cx);
						append_route_record(build, prev_route, true);
						return;
					}
					if (phdr.npayloads > 0)
					{
						int32	   *old_to_new = palloc_array(int32, phdr.npayloads);
						uint64	   *new_gens = palloc_array(uint64, nlive);

						for (uint32 i = 0; i < nlive; i++)
							new_gens[i] = live[i].derived_gen;
						for (uint32 i = 0; i < phdr.npayloads; i++)
						{
							int			ni = route_find_payload(new_gens, nlive, pgens[i]);

							old_to_new[i] = ni;
							if (ni >= 0)
								covered[ni] = true;
						}
						if (phdr.rdep_len > 0)
						{
							RouteRemapCtx rctx = {.rb = &rb, .old_to_new = old_to_new, .prev_n = phdr.npayloads};

							sift_rdep_for_each(pdata + phdr.rdep_off, phdr.rdep_len, route_remap_cb, &rctx);
						}
					}
				}
			}
		}
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(prev_cx);
	}
	for (uint32 i = 0; i < nlive && !rb.overflow; i++)
	{
		SiftPart   *part;
		const SiftSecDirEntry *deps_sec;

		if (covered[i])
			continue;
		MemoryContextSwitchTo(payload_cx);
		part = sift_part_open_desc(index, &live[i].part, SIFT_DERIVED_PART_ID);
		deps_sec = sift_part_section(part, SEC_LOOKUP_DEPS);
		if (deps_sec == NULL)
			sift_rdep_add_i64(&rb, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, i);
		else
		{
			const uint64 dlen = sift_part_section_length(index, part, deps_sec);
			const char *ddata = (const char *) sift_part_view_section(index, part, deps_sec);

			if (sift_deps_sec_validate_header(ddata, dlen, part->hdr.ngranules, spec64) == NULL)
			{
				SiftLookupDepsHdr dh;

				memcpy(&dh, ddata, sizeof(dh));
				if ((dh.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0)
					;			/* all-bypass payload never affected */
				else if ((dh.flags & SIFT_LDEP_HDR_HAS_RDEP) != 0)
				{
					uint64		rdep_off = MAXALIGN((uint64) dh.directory_off +
													(uint64) part->hdr.ngranules * sizeof(SiftLookupDepsSlot) +
													dh.data_bytes);

					if (rdep_off < dlen)
					{
						RouteAddKeyCtx kctx = {.rb = &rb, .pidx = i};

						sift_rdep_for_each_key(ddata + rdep_off, dlen - rdep_off, route_add_key_cb, &kctx);
					}
				}
				else
					sift_rdep_add_i64(&rb, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, i);
			}
			else
				sift_rdep_add_i64(&rb, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, i);
		}
		MemoryContextSwitchTo(cx);
		MemoryContextReset(payload_cx);
	}
	if (!rb.overflow)
		rdep_buf = sift_rdep_builder_finish(&rb, nlive, &rdep_len);
	if (!rb.overflow && (rdep_len == 0 || rdep_buf != NULL))
	{
		uint64		gens_end = sizeof(SiftLookupRouteHdr) + (uint64) nlive * sizeof(uint64);
		uint64		rdep_off = rdep_len > 0 ? MAXALIGN(gens_end) : 0;
		uint64		total_len = rdep_len > 0 ? rdep_off + rdep_len : gens_end;
		char	   *sec_buf = palloc0(total_len);
		SiftLookupRouteHdr *rh = (SiftLookupRouteHdr *) sec_buf;
		uint64	   *gens_out = (uint64 *) (sec_buf + sizeof(SiftLookupRouteHdr));
		SiftSecInput sec = {.tag = SEC_LOOKUP_ROUTE, .data = sec_buf, .len = total_len};
		SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = 1, .ncols = 1,
			.nrows = 0, .ngranules = 1, .sections = &sec, .nsections = 1,
			.inline_extent_cap = -1, .compress_sections = true};
		SiftDerivedRecord rec = {0};

		*rh = (SiftLookupRouteHdr) {
			.magic = SIFT_LOOKUP_ROUTE_MAGIC,
			.version = SIFT_LOOKUP_ROUTE_VERSION,
			.flags = 0,
			.npayloads = nlive,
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
		for (uint32 i = 0; i < nlive; i++)
			gens_out[i] = live[i].derived_gen;
		if (rdep_len > 0)
			memcpy(sec_buf + rdep_off, rdep_buf, rdep_len);
		in.part_gen = rec.link.derived_gen = sift_manifest_new_gen(index, 1);
		rec.link.src_gen = SIFT_LOOKUP_ROUTE_SRC_GEN;
		rec.part = sift_part_write(index, &in);
		sift_uncommitted_guard_track_part(&build->guard, &rec.part, SIFT_DERIVED_PART_ID);
		sift_lookup_deps_note_written(index, true);
		MemoryContextSwitchTo(saved);
		MemoryContextDelete(cx);
		append_route_record(build, &rec, false);
		return;
	}
	MemoryContextSwitchTo(saved);
	MemoryContextDelete(cx);
}
