#include "postgres.h"
#include "core/bounds.h"

#include "access/table.h"
#include "storage/lmgr.h"
#include "utils/snapmgr.h"
#include "agg/safety.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/lookup/raw_cube.h"
#include "port/pg_bitutils.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/stats_test.h"
#include "col/granule/part/int.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/span.h"

static bool
span(uint32 off, uint32 len, uint64 limit)
{
	return off >= sizeof(SiftDerivedListHdr) && sift_range_within(off, len, limit);
}

static bool
dict_decode(char *data, uint32 len, int out, SiftPartDict *dict)
{
	uint32		n;
	uint64		head;
	uint32	   *off;
	char	   *str;

	if (len < 2 * sizeof(uint32))
		return false;
	memcpy(&n, data, sizeof(n));
	head = ((uint64) n + 2) * sizeof(uint32);
	if (head > len)
		return false;
	off = (uint32 *) (data + sizeof(n));
	str = data + head;
	if (off[0] != 0 || off[n] != len - head)
		return false;
	for (uint32 i = 0; i < n; i++)
	{
		if (off[i + 1] < off[i] || off[i + 1] > off[n])
			return false;
		if (i > 0)
		{
			uint32		a = off[i] - off[i - 1],
						b = off[i + 1] - off[i];
			int			cmp = memcmp(str + off[i - 1], str + off[i], Min(a, b));

			if (cmp > 0 || (cmp == 0 && a >= b))
				return false;
		}
	}
	*dict = (SiftPartDict) {.col = SIFT_DERIVED_LEAF(out),.kind = SIFT_DICT_KIND_STR,.n = n,.off = off,.bytes = str};
	return true;
}

static const char *
decode_prefix(const void *section, uint64 size, uint64 len, int ncols, SiftDerivedListHdr *h, SiftPartDict *dict)
{
	const char *data = section;
	uint64		end = sizeof(*h);

	if (size < sizeof(*h))
		return "the derived list header is truncated";
	memcpy(h, data, sizeof(*h));
	if (h->magic != SIFT_DERIVED_MAGIC || h->version != SIFT_DERIVED_VERSION || (h->flags & ~(SIFT_DERIVED_LIST_BYPASS_ONLY | SIFT_DERIVED_LIST_REFS | SIFT_DERIVED_LIST_DEPS)) != 0 ||
		h->n_out < 1 || h->n_out > 2 || h->fk_leaf < 0 || h->fk_leaf >= ncols || h->list_group1 < 1 || h->list_group1 > ncols ||
		h->bypass_leaf < -1 || h->bypass_leaf >= ncols || h->raw_key_leaf[0] < 0 || h->raw_key_leaf[0] >= ncols ||
		h->raw_key_leaf[1] < -1 || h->raw_key_leaf[1] >= ncols || h->entity_pk_attnum < 1 ||
		h->entity_attr_attnum < 1 || h->lk_attr_attnum < 1 || h->lk_key_attnum[0] < 1 ||
		!OidIsValid(h->entity_relid) || !OidIsValid(h->entity_jrnl_oid) || !OidIsValid(h->lookup_relid) || !OidIsValid(h->lookup_jrnl_oid))
		return "the derived list header has invalid fields";
	if (h->preagg_off > size || h->preagg_off % MAXIMUM_ALIGNOF != 0 ||
		!span(h->preagg_off, h->preagg_len, len) || (uint64) h->preagg_off + h->preagg_len != len)
		return "the embedded pre-aggregate lies outside the derived list";
	if (h->where_str_len != 0)
	{
		if (!span(h->where_str_off, h->where_str_len, h->preagg_off) || memchr(data + h->where_str_off, 0, h->where_str_len))
			return "the derived list predicate is invalid";
		end = (uint64) h->where_str_off + h->where_str_len;
	}
	for (int i = 0; i < h->n_out; i++)
	{
		if (h->out_attnum[i] < 1 || h->dict_off[i] < end || h->dict_off[i] % sizeof(uint32) != 0 ||
			!span(h->dict_off[i], h->dict_len[i], h->preagg_off) || !dict_decode((char *) data + h->dict_off[i], h->dict_len[i], i, &dict[i]))
			return "a derived list dictionary is invalid";
		end = (uint64) h->dict_off[i] + h->dict_len[i];
	}
	return NULL;
}

const char *
sift_derived_list_decode(const void *section, uint64 len, int ncols, SiftDerivedListHdr *h, SiftPartDict *dict)
{
	return decode_prefix(section, len, len, ncols, h, dict);
}

static bool
read_dependencies(SiftDerivedListPart *dlp, const char *data, uint64 off, uint32 ng)
{
	const SiftDerivedListHdr *h = &dlp->hdr;
	const uint64 bitmap = MAXALIGN(sift_derived_list_dependency_bytes(ng));
	const uint64 dir_bytes = (uint64) ng * sizeof(SiftDerivedListRefSpan);
	uint64		used = 0;

	if (h->preagg_off == off)
		return !(h->flags & SIFT_DERIVED_LIST_REFS);
	if (bitmap == 0 || (h->flags & SIFT_DERIVED_LIST_BYPASS_ONLY) || off + bitmap > h->preagg_off)
		return false;
	dlp->dependent = (const uint8 *) data + off;
	off += bitmap;
	if (!(h->flags & SIFT_DERIVED_LIST_REFS))
		return off == h->preagg_off;
	if (off + dir_bytes > h->preagg_off)
		return false;
	dlp->refs = (const SiftDerivedListRefSpan *) (data + off);
	off += dir_bytes;
	dlp->ref_data = data + off;
	for (uint32 g = 0; g < ng; g++)
		if (dlp->refs[g].len != 0)
		{
			if (dlp->refs[g].off != used || !sift_range_within(used, dlp->refs[g].len, h->preagg_off - off))
				return false;
			used += dlp->refs[g].len;
		}
	return MAXALIGN(used) == h->preagg_off - off;
}

SiftDerivedListPart *
sift_derived_list_open(Relation rel, const SiftPart *part)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_DERIVED_LIST);
	MemoryContext cx, old;
	SiftDerivedListPart *dlp;
	SiftDerivedListHdr hdr;
	char	   *data;
	const char *error;

	if (!sec)
		return NULL;
	const uint64 len = sift_part_section_length(rel, part, sec);

	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(hdr), &hdr);
	if (hdr.preagg_off < sizeof(hdr) || hdr.preagg_off > len || !AllocSizeIsValid(hdr.preagg_off))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The derived list prefix lies outside the section.");
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived list");
	old = MemoryContextSwitchTo(cx);
	dlp = palloc0(sizeof(*dlp));
	dlp->cx = cx;
	dlp->source = rel;
	data = palloc(hdr.preagg_off);
	memcpy(data, &hdr, sizeof(hdr));
	sift_part_read_section_bytes(rel, part, sec, sizeof(hdr), hdr.preagg_off - sizeof(hdr), data + sizeof(hdr));
	error = decode_prefix(data, hdr.preagg_off, len, part->hdr.ncols, &dlp->hdr, dlp->dict);
	if (error)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The derived list section is damaged: %s.", error);
	if (dlp->hdr.where_str_len)
		dlp->where = pnstrdup((char *) data + dlp->hdr.where_str_off, dlp->hdr.where_str_len);
	{
		const int last = hdr.n_out - 1;
		const uint64 off = MAXALIGN((uint64) dlp->hdr.dict_off[last] + dlp->hdr.dict_len[last]);

		if (!read_dependencies(dlp, data, off, part->hdr.ngranules))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The derived list has invalid granule dependencies.");
	}
	{
		const SiftSecDirEntry *deps_sec = sift_part_section(part, SEC_LOOKUP_DEPS);

		if (deps_sec != NULL)
		{
			uint64		dlen = 0;
			char	   *ddata = sift_part_read_section(rel, part, SEC_LOOKUP_DEPS, &dlen);
			uint64		spec64 = sift_kj_make_spec(dlp->hdr.lk_attr_attnum, dlp->hdr.lk_key_attnum[0], dlp->hdr.lk_key_attnum[1]);
			const char *derr = sift_deps_sec_validate_spec(ddata, dlen, part->hdr.ngranules, spec64);

			if (derr != NULL)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The lookup dependencies section is damaged: %s.", derr);
			dlp->deps_v2_hdr = (const SiftLookupDepsHdr *) ddata;
			dlp->deps_v2_slots = dlp->deps_v2_hdr->directory_off != 0 ?
				(const SiftLookupDepsSlot *) (ddata + dlp->deps_v2_hdr->directory_off) : NULL;
			dlp->deps_v2_data = ddata;
			dlp->deps_v2_len = dlen;
			if (dlp->deps_v2_hdr->flags & SIFT_LDEP_HDR_HAS_RDEP)
			{
				uint64		rdep_off = MAXALIGN((uint64) dlp->deps_v2_hdr->directory_off +
												(uint64) part->hdr.ngranules * sizeof(SiftLookupDepsSlot) +
												dlp->deps_v2_hdr->data_bytes);

				if (rdep_off < dlen)
				{
					dlp->rdep_data = ddata + rdep_off;
					dlp->rdep_len = dlen - rdep_off;
				}
			}
		}
	}
	dlp->preagg = sift_preagg_part_open_embedded(rel, part, SEC_DERIVED_LIST, dlp->hdr.preagg_off, dlp->hdr.preagg_len, dlp->hdr.n_out);
	dlp->raw_cube = sift_lookup_raw_open(rel, part, cx);
	MemoryContextSwitchTo(old);
	return dlp;
}

void
sift_derived_list_close(SiftDerivedListPart *dlp)
{
	MemoryContextDelete(dlp->cx);
}

const SiftPartDict *
sift_derived_list_dict(const SiftDerivedListPart *dlp, int out_idx)
{
	Assert(out_idx >= 0 && out_idx < dlp->hdr.n_out);
	return &dlp->dict[out_idx];
}

static bool
unchanged(Oid heap_oid, Oid journal_oid, RelFileLocator heap_loc, RelFileLocator journal_loc, const SiftConnStamp *stamp, Snapshot snap, uint64 attrs)
{
	Relation	heap;
	Relation	journal;
	bool		ok;

	if (!ConditionalLockRelationOid(heap_oid, AccessShareLock))
		return false;
	if (!ConditionalLockRelationOid(journal_oid, AccessShareLock))
	{
		UnlockRelationOid(heap_oid, AccessShareLock);
		return false;
	}
	heap = try_table_open(heap_oid, NoLock);
	journal = heap ? try_index_open(journal_oid, NoLock) : NULL;
	ok = journal != NULL && RelFileLocatorEquals(heap_loc, heap->rd_locator) && RelFileLocatorEquals(journal_loc, journal->rd_locator) &&
		!agg_relid_has_rls(heap_oid) && sift_list_lookup_journal(journal, heap_oid) &&
		(!stamp || sift_f2_journal_unaffected(heap, journal, stamp, snap, attrs) || sift_jrnl_unchanged(heap, journal, stamp, snap));
	if (journal)
		index_close(journal, NoLock);
	if (heap)
		table_close(heap, NoLock);
	if (!ok)
	{
		UnlockRelationOid(journal_oid, AccessShareLock);
		UnlockRelationOid(heap_oid, AccessShareLock);
	}
	return ok;
}

static uint64
entity_attrs_mask(const SiftDerivedListHdr *h)
{
	return sift_journal_attr(h->entity_pk_attnum) | sift_journal_attr(h->entity_attr_attnum);
}

static uint64
lookup_attrs_mask(const SiftDerivedListHdr *h, bool has_where)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, lookup_attrs_mask_visits, count));
	uint64		lookup = sift_journal_attr(h->lk_attr_attnum) | sift_journal_attr(h->lk_key_attnum[0]);

	if (h->lk_key_attnum[1] > 0)
		lookup |= sift_journal_attr(h->lk_key_attnum[1]);
	for (int i = 0; i < h->n_out; i++)
		lookup |= sift_journal_attr(h->out_attnum[i]);
	if (has_where)
		lookup = UINT64_MAX;
	return lookup;
}

static bool
mvcc_lock(const SiftDerivedListHdr *h, Snapshot snap, bool dependent)
{
	sift_phase_visit(sift_resource_id(col_journal_update, mvcc_lock_visits, count));
	uint64		entity = entity_attrs_mask(h);
	uint64		lookup = lookup_attrs_mask(h, h->where_str_len != 0);

	if (!unchanged(h->entity_relid, h->entity_jrnl_oid, h->entity_rel_loc, h->entity_jrnl_loc, dependent ? &h->entity_stamp : NULL, snap, entity))
		return false;
	if (unchanged(h->lookup_relid, h->lookup_jrnl_oid, h->lookup_rel_loc, h->lookup_jrnl_loc, dependent ? &h->lookup_stamp : NULL, snap, lookup))
		return true;
	UnlockRelationOid(h->entity_jrnl_oid, AccessShareLock);
	UnlockRelationOid(h->entity_relid, AccessShareLock);
	return false;
}

bool
sift_derived_list_granule_dependent(const SiftDerivedListPart *dlp, uint32 g)
{
	if (dlp->deps_v2_hdr != NULL && (dlp->deps_v2_hdr->flags & SIFT_LDEP_HDR_BYPASS_ONLY))
		return false;
	if (dlp->deps_v2_slots != NULL)
		return !(dlp->deps_v2_slots[g].flags & SIFT_LDEP_SLOT_BYPASS);
	return !(dlp->hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) &&
		(dlp->dependent == NULL || ((dlp->dependent[g / 8] >> (g % 8)) & 1));
}

const SiftLookupDirtyView *
sift_derived_list_dirty_view(SiftDerivedListCache *cache, const SiftDerivedListHdr *h)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, dirty_view_visits, count));
	const SiftListLookupResolved *r = &cache->r;
	SiftLookupDirtyKey dkey;
	SiftLookupDirtyView *entry;
	bool		found;
	MemoryContext old;
	AttrNumber	key_att;
	SiftJournalDirty ent = {0};
	SiftJournalDirty lk = {0};
	uint32		spec_sig;

	if (cache->validation || !RelFileLocatorEquals(h->entity_rel_loc, r->heap[0]->rd_locator) ||
		!RelFileLocatorEquals(h->entity_jrnl_loc, r->journal[0]->rd_locator) ||
		!RelFileLocatorEquals(h->lookup_rel_loc, r->heap[1]->rd_locator) ||
		!RelFileLocatorEquals(h->lookup_jrnl_loc, r->journal[1]->rd_locator))
		return NULL;
	if (cache->dirty_views == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(SiftLookupDirtyKey),.entrysize = sizeof(SiftLookupDirtyView),.hcxt = cache->cx};

		cache->dirty_views = hash_create("sift lookup dirty views", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	memset(&dkey, 0, sizeof(dkey));
	dkey.entity_stamp = h->entity_stamp;
	dkey.lookup_stamp = h->lookup_stamp;
	entry = hash_search(cache->dirty_views, &dkey, HASH_ENTER, &found);
	if (found)
		return entry;
	old = MemoryContextSwitchTo(cache->cx);
	memset((char *) entry + sizeof(dkey), 0, sizeof(*entry) - sizeof(dkey));
	spec_sig = sift_lookup_spec_sig(h->lk_attr_attnum, h->lk_key_attnum[0], h->lk_key_attnum[1]);
	const uint64 spec64 = sift_kj_make_spec(h->lk_attr_attnum, h->lk_key_attnum[0], h->lk_key_attnum[1]);
	if (OidIsValid(sift_f2_journal_key(r->heap[0], r->journal[0], &key_att)) && key_att == r->entity_pk &&
		sift_f2_journal_dirty(r->heap[0], r->journal[0], &h->entity_stamp, cache->snap,
							  entity_attrs_mask(h), 0, 0, &ent) == SIFT_CONN_OK)
	{
		entry->entity_exact = ent.ok;
		entry->entity_unkeyed_add = ent.has_unkeyed_add;
		entry->entity_unchanged = ent.unchanged;
		entry->entity_ids = ent.keys;
	}
	if (sift_f2_journal_dirty(r->heap[1], r->journal[1], &h->lookup_stamp, cache->snap,
							  lookup_attrs_mask(h, h->where_str_len != 0 || r->where != NULL), spec_sig, spec64, &lk) == SIFT_CONN_OK)
	{
		entry->lookup_exact = lk.ok && lk.map_exact;
		entry->lookup_unchanged = lk.unchanged;
		entry->map_hashes = lk.map_hashes;
		sift_conn_keys_free(&lk.keys);
	}
	MemoryContextSwitchTo(old);
	return entry;
}

bool
sift_derived_list_refs_match(const SiftDerivedListPart *dlp, uint32 g, SiftDerivedListCache *cache, bool *route_changed)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, derived_list_refs_match_visits, count));
	SiftSpan	refs;
	const SiftLookupDirtyView *dirty;
	uint64		refs_off = 0;
	bool		corrupt = false;
	bool		skip_unlisted_fk;
	uint32		spec_sig = 0;

	if (route_changed != NULL)
		*route_changed = false;
	if (dlp->deps_v2_hdr != NULL && (dlp->deps_v2_hdr->flags & SIFT_LDEP_HDR_BYPASS_ONLY))
		return true;
	if (dlp->deps_v2_slots != NULL)
	{
		if (dlp->deps_v2_slots[g].refs_len == 0)
			return false;
	}
	else if (dlp->refs == NULL || dlp->refs[g].len == 0)
		return false;
	dirty = sift_derived_list_dirty_view(cache, &dlp->hdr);
	if (sift_lookup_deps_pruned(dlp, g, dirty, &refs_off, &corrupt))
		return true;
	if (corrupt)
		goto damaged;
	skip_unlisted_fk = dirty != NULL && dirty->lookup_unchanged && dirty->entity_exact;
	if (route_changed != NULL)
		spec_sig = sift_lookup_spec_sig(dlp->hdr.lk_attr_attnum, dlp->hdr.lk_key_attnum[0], dlp->hdr.lk_key_attnum[1]);
	if (dlp->deps_v2_slots != NULL)
		refs = sift_span_make(dlp->deps_v2_data + dlp->deps_v2_slots[g].refs_off, dlp->deps_v2_slots[g].refs_len);
	else
		refs = sift_span_make(dlp->ref_data + dlp->refs[g].off + refs_off, dlp->refs[g].len - refs_off);
	while (sift_span_remaining(refs) != 0)
	{
		SiftDerivedListRef ref;
		SiftDerivedLookupKey key = {0};
		SiftDerivedLookupEntry scratch;
		SiftDerivedLookupEntry *entry = NULL;
		const SiftDerivedStr *attr;
		SiftSpan	bytes;

		if (!sift_span_try_take(&refs, sizeof(ref), &bytes))
			goto damaged;
		memcpy(&ref, sift_span_ptr(bytes), sizeof(ref));
		if (ref.key_len[0] == PG_UINT32_MAX || ((ref.key_len[1] == PG_UINT32_MAX) != (dlp->hdr.lk_key_attnum[1] == 0)))
			goto damaged;
		for (int i = 0; i < 2; i++)
			if (ref.key_len[i] != PG_UINT32_MAX)
			{
				if (!sift_span_try_take(&refs, ref.key_len[i], &bytes))
					goto damaged;
				key.p[i + 1] = (const char *) sift_span_ptr(bytes);
				key.len[i + 1] = ref.key_len[i];
			}
		/* An unkeyed insert can fill a missing lookup, but cannot replace an existing unique entity. */
		if (skip_unlisted_fk && (!dirty->entity_unkeyed_add || ref.out_len[0] != PG_UINT32_MAX) &&
			!sift_conn_has(&dirty->entity_ids, ref.fk))
		{
			for (int i = 0; i < dlp->hdr.n_out; i++)
				if (ref.out_len[i] != PG_UINT32_MAX && !sift_span_try_take(&refs, ref.out_len[i], &bytes))
					goto damaged;
			continue;
		}
		if (!sift_derived_cache_entity(cache, ref.fk, &attr))
			return false;
		if (attr)
		{
			key.p[0] = attr->data;
			key.len[0] = attr->len;
			entry = sift_derived_cache_probe(cache, &key, &scratch);
			if (entry != NULL && entry->invalid)
				return false;
		}
		for (int i = 0; i < dlp->hdr.n_out; i++)
		{
			const SiftDerivedStr *out = entry != NULL ? entry->out[i] : NULL;

			if (ref.out_len[i] == PG_UINT32_MAX)
			{
				if (out != NULL)
					return false;
			}
			else
			{
				if (!sift_span_try_take(&refs, ref.out_len[i], &bytes))
					goto damaged;
				if (out == NULL || out->len != ref.out_len[i] || memcmp(out->data, sift_span_ptr(bytes), out->len) != 0)
					return false;
			}
		}
		if (route_changed != NULL && attr != NULL)
		{
			int64		h_fresh = (int64) sift_map_key_hash(spec_sig, key.p[0], key.len[0],
															key.p[1], key.len[1], key.p[2], key.len[2]);

			if (!sift_lookup_deps_has_map(dlp, g, h_fresh))
				*route_changed = true;
		}
	}
	return true;

damaged:
	SIFT_SEG_CORRUPT(dlp->source, dlp->preagg->part->hdr.part_gen, "A derived list granule reference is truncated.");
}

bool
sift_derived_list_slots_current(SiftDerivedListPart *lookup, uint32 count, Relation base, const SiftColSchema *schema, Snapshot snap)
{
	Relation index = lookup->source;
	const SiftPreaggIndexOptions *options = (const SiftPreaggIndexOptions *) index->rd_options;
	const char *list = sift_list_lookup_option(index);
	SiftMemTracker validation;

	if ((lookup->deps_v2_hdr != NULL && (lookup->deps_v2_hdr->flags & SIFT_LDEP_HDR_BYPASS_ONLY)) ||
		(lookup->dependent != NULL && pg_popcount((const char *) lookup->dependent, sift_derived_list_dependency_bytes(count)) == 0))
		return true;
	if (!list || (!lookup->refs && !lookup->deps_v2_slots))
		return false;
	sift_mem_init(&validation, "sift lookup validation", lookup->cx, true, SIFT_BUDGET_WORK_MEM, 1, 1);
	MemoryContext old = MemoryContextSwitchTo(validation.root_cx);
	const SiftListLookupSource source = {.index = index,.base = base,.schema = schema,
		.decl = sift_list_lookup_parse(list, GET_STRING_RELOPTION(options, unnest))};
	SiftDerivedListCache *cache = sift_derived_cache_open(&source, schema->ncols, NULL, snap, validation.root_cx, &validation);

	MemoryContextSwitchTo(old);
	const bool ok = cache && sift_derived_list_matches_view(lookup,
		&(SiftDerivedListBuildView) {.snapshot = cache->snap,.header = cache->h,.where = (char *) cache->r.where}) &&
		sift_derived_list_refs_current(lookup, 0, lookup->preagg->hdr.ngranules, cache, false);

	if (cache)
		sift_derived_cache_close(cache, AccessShareLock);
	sift_mem_end(&validation);
	return ok;
}

bool
sift_derived_list_mvcc_ok(const SiftDerivedListPart *dlp, Snapshot snap)
{
	return mvcc_lock(&dlp->hdr, snap, !(dlp->hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY));
}

bool
sift_derived_list_mvcc_bypass(const SiftDerivedListPart *dlp, Snapshot snap)
{
	return (dlp->dependent != NULL || dlp->deps_v2_slots != NULL) && mvcc_lock(&dlp->hdr, snap, false);
}

bool
sift_derived_list_matches_view(const SiftDerivedListPart *part, const SiftDerivedListBuildView *view)
{
	const SiftDerivedListHdr *a = &part->hdr;
	const SiftDerivedListHdr *b = &view->header;

	return view->snapshot && a->entity_relid == b->entity_relid && a->entity_jrnl_oid == b->entity_jrnl_oid &&
		a->lookup_relid == b->lookup_relid && a->lookup_jrnl_oid == b->lookup_jrnl_oid &&
		a->fk_leaf == b->fk_leaf && a->list_group1 == b->list_group1 && a->bypass_leaf == b->bypass_leaf && a->n_out == b->n_out &&
		memcmp(a->raw_key_leaf, b->raw_key_leaf, sizeof(a->raw_key_leaf)) == 0 && memcmp(a->out_attnum, b->out_attnum, sizeof(a->out_attnum)) == 0 &&
		a->entity_pk_attnum == b->entity_pk_attnum && a->entity_attr_attnum == b->entity_attr_attnum && a->lk_attr_attnum == b->lk_attr_attnum &&
		memcmp(a->lk_key_attnum, b->lk_key_attnum, sizeof(a->lk_key_attnum)) == 0 &&
		((part->where == NULL && view->where == NULL) || (part->where && view->where && strcmp(part->where, view->where) == 0));
}

void
sift_derived_list_unlock(const SiftDerivedListPart *dlp)
{
	const SiftDerivedListHdr *h = &dlp->hdr;

	UnlockRelationOid(h->lookup_jrnl_oid, AccessShareLock);
	UnlockRelationOid(h->lookup_relid, AccessShareLock);
	UnlockRelationOid(h->entity_jrnl_oid, AccessShareLock);
	UnlockRelationOid(h->entity_relid, AccessShareLock);
}

void
sift_derived_list_view_end(SiftDerivedListBuildView *view)
{
	if (!view)
		return;
	if (view->cache)
	{
		sift_derived_cache_close(view->cache, view->cache->published ? NoLock : AccessShareLock);
		view->cache = NULL;
	}
	if (view->owns_snapshot)
	{
		UnregisterSnapshot(view->snapshot);
		if (view->probe != NULL)
			pfree((void *) view->probe);
	}
	view->probe = NULL;
	view->probe_bytes = 0;
	if (view->where)
		pfree(view->where);
	view->where = NULL;
	view->snapshot = NULL;
	view->owns_snapshot = false;
	view->cache_failed = false;
}

bool
sift_derived_list_refs_current(const SiftDerivedListPart *src, uint32 first_slot, uint32 nslots,
							   SiftDerivedListCache *cache, bool require_same_route)
{
	return sift_lookup_refs_current_rdep(src, first_slot, nslots, cache, require_same_route);
}

bool
sift_derived_list_part_current(const SiftListLookupSource *source, int ncols, SiftDerivedListBuildView *view,
							   const SiftDerivedListPart *src, uint32 first_slot, uint32 nslots,
							   struct SiftJournalVerdict *verdict, bool *stamps_current)
{
	SiftDerivedListCache *cache;

	*stamps_current = false;
	if (view == NULL || view->snapshot == NULL || !sift_derived_list_matches_view(src, view))
		return false;
	if (sift_derived_list_stamps_current(verdict, src, view->snapshot))
	{
		*stamps_current = true;
		return true;
	}
	if (view->cache_failed)
		return false;
	if (view->cache != NULL && view->cache->ncols == ncols)
		cache = view->cache;
	else
	{
		cache = sift_derived_cache_open(source, ncols, view, NULL, view->cx ? view->cx : CurrentMemoryContext, NULL);
		if (cache == NULL)
		{
			view->cache_failed = true;
			return false;
		}
		if (view->cache == NULL)
			view->cache = cache;
	}
	return sift_derived_list_refs_current(src, first_slot, nslots, cache, true);
}

typedef struct RdepBmCtx
{
	uint8	   *bm;
	uint32		ng;
	uint32		nset;
} RdepBmCtx;

static void
rdep_mark_slice(void *arg, uint32 slice_id)
{
	RdepBmCtx  *c = (RdepBmCtx *) arg;

	if (slice_id < c->ng)
	{
		uint8		mask = (uint8) (1U << (slice_id & 7));

		if ((c->bm[slice_id >> 3] & mask) == 0)
		{
			c->bm[slice_id >> 3] |= mask;
			c->nset++;
		}
	}
}

bool
sift_lookup_rdep_dirty_granules(const SiftDerivedListPart *dlp, uint32 ng,
								const SiftLookupDirtyView *dirty,
								uint8 **dirty_bm_out, uint32 *nchanged_out)
{
	uint64		spec64;
	RdepBmCtx	ctx;

	*dirty_bm_out = NULL;
	*nchanged_out = 0;
	if (dlp == NULL || dlp->rdep_data == NULL || dirty == NULL || ng == 0)
		return false;
	if (!dirty->entity_unchanged && (!dirty->entity_exact || dirty->entity_unkeyed_add))
		return false;
	if (!dirty->lookup_unchanged && !dirty->lookup_exact)
		return false;
	spec64 = sift_kj_make_spec(dlp->hdr.lk_attr_attnum, dlp->hdr.lk_key_attnum[0], dlp->hdr.lk_key_attnum[1]);
	ctx = (RdepBmCtx) {.bm = palloc0((ng + 7) / 8), .ng = ng, .nset = 0};
	(void) sift_rdep_lookup_i64(dlp->rdep_data, dlp->rdep_len,
								SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0,
								rdep_mark_slice, &ctx);
	if (!dirty->entity_unchanged)
		for (uint32 i = 0; i < dirty->entity_ids.n; i++)
			(void) sift_rdep_lookup_i64(dlp->rdep_data, dlp->rdep_len,
										SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64,
										dirty->entity_ids.keys[i], rdep_mark_slice, &ctx);
	if (!dirty->lookup_unchanged)
		for (uint32 i = 0; i < dirty->map_hashes.n; i++)
			(void) sift_rdep_lookup_hash(dlp->rdep_data, dlp->rdep_len,
										 SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64,
										 (uint64) dirty->map_hashes.keys[i], NULL, 0,
										 rdep_mark_slice, &ctx);
	SIFT_PREAGG_STAT_ADD(logical_slices_changed, ctx.nset);
	*dirty_bm_out = ctx.bm;
	*nchanged_out = ctx.nset;
	return true;
}

bool
sift_lookup_granule_current_rdep(const SiftDerivedListPart *src, uint32 g,
								 SiftDerivedListCache *cache)
{
	SiftDerivedListPart *msrc = unconstify(SiftDerivedListPart *, src);

	if (!sift_derived_list_granule_dependent(src, g))
	{
		SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		return true;
	}
	if (!msrc->rdep_dirty_ready)
	{
		const SiftLookupDirtyView *dirty = sift_derived_list_dirty_view(cache, &src->hdr);
		uint32		nchanged = 0;
		MemoryContext old = MemoryContextSwitchTo(msrc->cx);

		(void) sift_lookup_rdep_dirty_granules(src, src->preagg->hdr.ngranules, dirty,
											   &msrc->rdep_dirty_bm, &nchanged);
		MemoryContextSwitchTo(old);
		msrc->rdep_dirty_ready = true;
	}
	if (msrc->rdep_dirty_bm != NULL && (msrc->rdep_dirty_bm[g >> 3] & (1U << (g & 7))) == 0)
	{
		SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		return true;
	}
	{
		const bool	unchanged = sift_derived_list_refs_match(src, g, cache, NULL);

		if (unchanged)
			SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		return unchanged;
	}
}

bool
sift_lookup_refs_current_rdep(const SiftDerivedListPart *src,
							  uint32 first_slot, uint32 nslots,
							  SiftDerivedListCache *cache,
							  bool require_same_route)
{
	const uint32 ng = src->preagg->hdr.ngranules;
	const SiftLookupDirtyView *dirty = sift_derived_list_dirty_view(cache, &src->hdr);
	uint8	   *dirty_bm = NULL;
	uint32		nchanged = 0;

	if ((uint64) first_slot + nslots > ng)
		return false;
	if (sift_lookup_rdep_dirty_granules(src, ng, dirty, &dirty_bm, &nchanged))
	{
		for (uint32 g = first_slot; g < first_slot + nslots; g++)
		{
			bool		route_changed = false;
			bool		unchanged;

			if ((dirty_bm[g >> 3] & (1U << (g & 7))) == 0)
			{
				SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
				continue;
			}
			unchanged = !sift_derived_list_granule_dependent(src, g) ||
				sift_derived_list_refs_match(src, g, cache, require_same_route ? &route_changed : NULL);
			if (unchanged && !route_changed)
				SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
			MemoryContextReset(cache->scratch_cx);
			if (!unchanged || (require_same_route && route_changed))
			{
				pfree(dirty_bm);
				return false;
			}
		}
		pfree(dirty_bm);
		return true;
	}
	for (uint32 g = first_slot; g < first_slot + nslots; g++)
	{
		bool		route_changed = false;
		const bool	unchanged = !sift_derived_list_granule_dependent(src, g) ||
			sift_derived_list_refs_match(src, g, cache, require_same_route ? &route_changed : NULL);

		if (unchanged && !route_changed)
			SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		MemoryContextReset(cache->scratch_cx);
		if (!unchanged || (require_same_route && route_changed))
			return false;
	}
	return true;
}

static uint64
ldep_slot_fk_bytes(const SiftDerivedListPart *dlp, const SiftLookupDepsSlot *s)
{
	if (s->nfks == 0 || s->fk_codec == SIFT_LDEP_CODEC_NONE)
		return 0;
	if (s->fk_codec == SIFT_LDEP_CODEC_PACKED_OFF)
		return ldep_packed_bytes(s->nfks, ((const uint8 *) (dlp->deps_v2_data + s->fk_off))[0]);
	return (uint64) s->nfks * sizeof(int64);
}

void *
sift_deps_sec_slice(const SiftDerivedListPart *dlp, uint32 first_slot, uint32 ng,
					uint64 *len_out, bool *has_refs_out)
{
	uint64		dir_end, payload = 0, off;
	bool		any_dep = false, any_refs = false, any_packed = false;
	char	   *buf;
	SiftLookupDepsHdr *dh;
	SiftLookupDepsSlot *slots;

	*len_out = 0;
	if (has_refs_out != NULL)
		*has_refs_out = false;
	if (dlp == NULL || dlp->deps_v2_slots == NULL || ng == 0 ||
		(uint64) first_slot + ng > dlp->preagg->hdr.ngranules)
		return NULL;
	dir_end = sizeof(SiftLookupDepsHdr) + (uint64) ng * sizeof(SiftLookupDepsSlot);
	for (uint32 k = 0; k < ng; k++)
	{
		const SiftLookupDepsSlot *s = &dlp->deps_v2_slots[first_slot + k];

		if (s->flags & SIFT_LDEP_SLOT_BYPASS)
			continue;
		any_dep = true;
		if (s->fk_codec == SIFT_LDEP_CODEC_PACKED_OFF)
			any_packed = true;
		payload += ldep_slot_fk_bytes(dlp, s) + (uint64) s->nmaps * sizeof(int64) + s->refs_len;
		if (s->refs_len > 0)
			any_refs = true;
	}
	buf = palloc0(dir_end + payload);
	dh = (SiftLookupDepsHdr *) buf;
	*dh = (SiftLookupDepsHdr) {
		.magic = SIFT_LOOKUP_DEPS_MAGIC,
		.version = any_packed ? SIFT_LOOKUP_DEPS_VERSION_V2 : SIFT_LOOKUP_DEPS_VERSION,
		.flags = (!any_dep ? SIFT_LDEP_HDR_BYPASS_ONLY : 0) | (any_refs ? SIFT_LDEP_HDR_HAS_REFS : 0),
		.ngranules = ng,
		.directory_off = sizeof(SiftLookupDepsHdr),
		.spec = sift_kj_make_spec(dlp->hdr.lk_attr_attnum, dlp->hdr.lk_key_attnum[0], dlp->hdr.lk_key_attnum[1]),
		.data_bytes = payload
	};
	slots = (SiftLookupDepsSlot *) (buf + sizeof(SiftLookupDepsHdr));
	off = dir_end;
	for (uint32 k = 0; k < ng; k++)
	{
		const SiftLookupDepsSlot *s = &dlp->deps_v2_slots[first_slot + k];
		const uint64 fks_sz = ldep_slot_fk_bytes(dlp, s);
		const uint64 maps_sz = (uint64) s->nmaps * sizeof(int64);

		slots[k] = *s;
		slots[k].fk_off = slots[k].map_off = slots[k].refs_off = 0;
		if (s->flags & SIFT_LDEP_SLOT_BYPASS)
			continue;
		if (fks_sz > 0)
		{
			slots[k].fk_off = (uint32) off;
			memcpy(buf + off, dlp->deps_v2_data + s->fk_off, fks_sz);
			off += fks_sz;
		}
		if (maps_sz > 0)
		{
			slots[k].map_off = (uint32) off;
			memcpy(buf + off, dlp->deps_v2_data + s->map_off, maps_sz);
			off += maps_sz;
		}
		if (s->refs_len > 0)
		{
			slots[k].refs_off = (uint32) off;
			memcpy(buf + off, dlp->deps_v2_data + s->refs_off, s->refs_len);
			off += s->refs_len;
		}
	}
	*len_out = dir_end + payload;
	if (has_refs_out != NULL)
		*has_refs_out = any_refs;
	return buf;
}
