#include "postgres.h"
#include "core/bounds.h"

#include "access/table.h"
#include "optimizer/optimizer.h"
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
#include "core/steps.h"

static bool
span(uint32 off, uint32 len, uint64 limit)
{
	return off >= sizeof(SiftDerivedListHdr) && sift_range_within(off, len, limit);
}

static bool
dict_decode(char *data, uint32 len, int out, SiftPartDict *dict)
{
	return sift_lookup_dict_decode(data, len, out, true, dict);
}

static const char *
validate_hdr_fields(const SiftDerivedListHdr *h, uint64 len, int ncols)
{
	if (h->magic != SIFT_DERIVED_MAGIC || h->version != SIFT_DERIVED_VERSION ||
		(h->flags & ~(SIFT_DERIVED_LIST_BYPASS_ONLY | SIFT_DERIVED_LIST_REFS | SIFT_DERIVED_LIST_DEPS)) != 0 ||
		h->n_out < 1 || h->n_out > 2 || h->fk_leaf < 0 || h->fk_leaf >= ncols || h->list_group1 < 1 || h->list_group1 > ncols ||
		h->bypass_leaf < -1 || h->bypass_leaf >= ncols || h->raw_key_leaf[0] < 0 || h->raw_key_leaf[0] >= ncols ||
		h->raw_key_leaf[1] < -1 || h->raw_key_leaf[1] >= ncols || h->entity_pk_attnum < 1 ||
		h->entity_attr_attnum < 1 || h->lk_attr_attnum < 1 || h->lk_key_attnum[0] < 1 ||
		!OidIsValid(h->entity_relid) || !OidIsValid(h->entity_jrnl_oid) || !OidIsValid(h->lookup_relid) || !OidIsValid(h->lookup_jrnl_oid))
		return "the derived list header has invalid fields";
	if (h->preagg_off % MAXIMUM_ALIGNOF != 0 ||
		!span(h->preagg_off, h->preagg_len, len) || (uint64) h->preagg_off + h->preagg_len != len)
		return "the embedded pre-aggregate lies outside the derived list";
	return NULL;
}

static const char *
decode_prefix(const void *section, uint64 size, uint64 len, int ncols, SiftDerivedListHdr *h, SiftPartDict *dict)
{
	const char *data = section;
	uint64		end = sizeof(*h);
	const char *err;

	if (size < sizeof(*h))
		return "the derived list header is truncated";
	memcpy(h, data, sizeof(*h));
	err = validate_hdr_fields(h, len, ncols);
	if (err != NULL)
		return err;
	if (h->preagg_off > size)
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

static void
load_deps_v2(Relation rel, const SiftPart *part, SiftDerivedListPart *dlp, bool full_validate)
{
	const SiftSecDirEntry *deps_sec = sift_part_section(part, SEC_LOOKUP_DEPS);

	if (deps_sec == NULL)
		return;
	{
		const uint64 dlen = sift_part_section_length(rel, part, deps_sec);
		const char *ddata = (const char *) sift_part_view_section(rel, part, deps_sec);
		const uint64 spec64 = sift_kj_make_spec(dlp->hdr.lk_attr_attnum, dlp->hdr.lk_key_attnum[0], dlp->hdr.lk_key_attnum[1]);
		const char *derr = full_validate ?
			sift_deps_sec_validate_spec(ddata, dlen, part->hdr.ngranules, spec64) :
			sift_deps_sec_validate_header(ddata, dlen, part->hdr.ngranules, spec64);

		if (derr != NULL)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The lookup dependencies section is damaged: %s.", derr);
		dlp->deps_v2_hdr = (const SiftLookupDepsHdr *) ddata;
		dlp->deps_v2_slots = dlp->deps_v2_hdr->directory_off != 0 ?
			(const SiftLookupDepsSlot *) (ddata + dlp->deps_v2_hdr->directory_off) : NULL;
		dlp->deps_v2_data = ddata;
		dlp->deps_v2_len = dlen;
		if ((dlp->deps_v2_hdr->flags & SIFT_LDEP_HDR_REFS_POOLED) != 0)
		{
			const uint64 dir_end = (uint64) dlp->deps_v2_hdr->directory_off +
				(uint64) part->hdr.ngranules * sizeof(SiftLookupDepsSlot);
			const char *perr = sift_deps_pool_parse(ddata, dir_end, dlp->deps_v2_hdr->data_bytes,
													false, NULL, &dlp->deps_pool_nstrings,
													&dlp->deps_pool_offs, &dlp->deps_pool_bytes);

			if (perr != NULL)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The lookup dependencies section is damaged: %s.", perr);
		}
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

static SiftDerivedListPart *
derived_list_open_impl(Relation rel, const SiftPart *part, bool load_deps)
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
	dlp->part = part;
	dlp->has_raw_cube = sift_part_section(part, SEC_LOOKUP_RAW_CUBE) != NULL;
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
	if (load_deps)
	{
		load_deps_v2(rel, part, dlp, true);
		dlp->deps_loaded = true;
	}
	else if (sift_part_section(part, SEC_LOOKUP_DEPS) == NULL)
		dlp->deps_loaded = true;
	dlp->preagg = sift_preagg_part_open_embedded(rel, part, SEC_DERIVED_LIST, dlp->hdr.preagg_off, dlp->hdr.preagg_len, dlp->hdr.n_out);
	MemoryContextSwitchTo(old);
	return dlp;
}

SiftDerivedListPart *
sift_derived_list_open(Relation rel, const SiftPart *part)
{
	return derived_list_open_impl(rel, part, true);
}

SiftDerivedListPart *
sift_derived_list_open_query(Relation rel, const SiftPart *part)
{
	return derived_list_open_impl(rel, part, false);
}

SiftDerivedListPart *
sift_derived_list_open_plan(Relation rel, const SiftPart *part)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, derived_list_open_plan_visits, count));
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_DERIVED_LIST);
	MemoryContext cx, old;
	SiftDerivedListPart *dlp;
	SiftDerivedListHdr hdr;
	const char *error;
	uint64		len;

	if (!sec)
		return NULL;
	len = sift_part_section_length(rel, part, sec);
	if (len < sizeof(hdr))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The derived list header is truncated.");
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(hdr), &hdr);
	if (hdr.preagg_off < sizeof(hdr) || hdr.preagg_off > len || !AllocSizeIsValid(hdr.preagg_off))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The derived list prefix lies outside the section.");
	error = validate_hdr_fields(&hdr, len, part->hdr.ncols);
	if (error != NULL)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The derived list section is damaged: %s.", error);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived list plan");
	old = MemoryContextSwitchTo(cx);
	dlp = palloc0(sizeof(*dlp));
	dlp->cx = cx;
	dlp->source = rel;
	dlp->part = part;
	dlp->hdr = hdr;
	dlp->has_raw_cube = sift_part_section(part, SEC_LOOKUP_RAW_CUBE) != NULL;
	if (hdr.where_str_len != 0)
	{
		char	   *wbuf;

		if (!span(hdr.where_str_off, hdr.where_str_len, hdr.preagg_off))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The derived list predicate is invalid.");
		wbuf = palloc(hdr.where_str_len + 1);
		sift_part_read_section_bytes(rel, part, sec, hdr.where_str_off, hdr.where_str_len, wbuf);
		if (memchr(wbuf, 0, hdr.where_str_len) != NULL)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The derived list predicate is invalid.");
		wbuf[hdr.where_str_len] = '\0';
		dlp->where = wbuf;
	}
	MemoryContextSwitchTo(old);
	return dlp;
}

void
sift_derived_list_load_deps(SiftDerivedListPart *dlp)
{
	MemoryContext old;

	sift_phase_visit(sift_resource_id(col_lookup_deps, derived_list_load_deps_visits, count));
	if (dlp == NULL || dlp->deps_loaded)
		return;
	dlp->deps_loaded = true;
	old = MemoryContextSwitchTo(dlp->cx);
	if (sift_part_section(dlp->part, SEC_LOOKUP_DEPS) != NULL)
		load_deps_v2(dlp->source, dlp->part, dlp, false);
	else
	{
		const SiftSecDirEntry *sec = sift_part_section(dlp->part, SEC_DERIVED_LIST);
		const int	last = dlp->hdr.n_out - 1;
		const uint64 off = MAXALIGN((uint64) dlp->hdr.dict_off[last] + dlp->hdr.dict_len[last]);
		char	   *data = palloc(dlp->hdr.preagg_off);

		if (off > dlp->hdr.preagg_off)
			SIFT_SEG_CORRUPT(dlp->source, dlp->part->hdr.part_gen, "The derived list has invalid granule dependencies.");
		if (off < dlp->hdr.preagg_off)
			sift_part_read_section_bytes(dlp->source, dlp->part, sec, off,
										 dlp->hdr.preagg_off - off, data + off);
		if (!read_dependencies(dlp, data, off, dlp->part->hdr.ngranules))
			SIFT_SEG_CORRUPT(dlp->source, dlp->part->hdr.part_gen, "The derived list has invalid granule dependencies.");
	}
	MemoryContextSwitchTo(old);
}

SiftLookupRawCubePart *
sift_derived_list_raw_cube(const SiftDerivedListPart *dlp)
{
	SiftDerivedListPart *mdlp = unconstify(SiftDerivedListPart *, dlp);

	if (dlp == NULL || !dlp->has_raw_cube)
		return NULL;
	if (!mdlp->raw_cube_loaded)
	{
		mdlp->raw_cube = sift_lookup_raw_open(mdlp->source, mdlp->part, mdlp->cx);
		mdlp->raw_cube_loaded = true;
	}
	return mdlp->raw_cube;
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

static uint64
where_attrs_mask(List *qual)
{
	Bitmapset  *attnos = NULL;
	uint64		mask = 0;
	int			x = -1;

	pull_varattnos((Node *) qual, 1, &attnos);
	while ((x = bms_next_member(attnos, x)) >= 0)
	{
		const int	col = x + FirstLowInvalidHeapAttributeNumber;

		if (col <= 0 || col > 64)
		{
			bms_free(attnos);
			return UINT64_MAX;
		}
		mask |= sift_journal_attr((AttrNumber) col);
	}
	bms_free(attnos);
	return mask;
}

static uint64
entity_attrs_mask(const SiftDerivedListHdr *h)
{
	return sift_journal_attr(h->entity_pk_attnum) | sift_journal_attr(h->entity_attr_attnum);
}

static uint64
lookup_attrs_mask(const SiftDerivedListHdr *h, Relation index, Relation lookup_heap, const char *where_str, List *where_qual)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, lookup_attrs_mask_visits, count));
	uint64		lookup = sift_journal_attr(h->lk_attr_attnum) | sift_journal_attr(h->lk_key_attnum[0]);

	if (h->lk_key_attnum[1] > 0)
		lookup |= sift_journal_attr(h->lk_key_attnum[1]);
	for (int i = 0; i < h->n_out; i++)
		lookup |= sift_journal_attr(h->out_attnum[i]);
	if (where_qual != NIL)
		lookup |= where_attrs_mask(where_qual);
	else if (h->where_str_len != 0 || where_str != NULL)
	{
		if (where_str != NULL && index != NULL && lookup_heap != NULL)
		{
			MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup where attrs");
			MemoryContext old = MemoryContextSwitchTo(tmp);
			List	   *qual = NIL;

			if (sift_list_lookup_predicate(index, lookup_heap, where_str, &qual))
				lookup |= where_attrs_mask(qual);
			else
				lookup = UINT64_MAX;
			MemoryContextSwitchTo(old);
			MemoryContextDelete(tmp);
		}
		else
			lookup = UINT64_MAX;
	}
	return lookup;
}

static bool
unchanged(Oid heap_oid, Oid journal_oid, RelFileLocator heap_loc, RelFileLocator journal_loc,
		  const SiftConnStamp *stamp, Snapshot snap, uint64 attrs, const SiftDerivedListPart *lookup_dlp)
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
		!agg_relid_has_rls(heap_oid) && sift_list_lookup_journal(journal, heap_oid);
	if (ok && stamp != NULL && !sift_jrnl_unchanged(heap, journal, stamp, snap))
	{
		const uint64 mask = lookup_dlp != NULL ?
			lookup_attrs_mask(&lookup_dlp->hdr, lookup_dlp->source, heap, lookup_dlp->where, NIL) : attrs;

		ok = sift_f2_journal_unaffected(heap, journal, stamp, snap, mask);
	}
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

static bool
mvcc_lock(const SiftDerivedListPart *dlp, Snapshot snap, bool dependent)
{
	const SiftDerivedListHdr *h = &dlp->hdr;

	sift_phase_visit(sift_resource_id(col_journal_update, mvcc_lock_visits, count));
	if (!unchanged(h->entity_relid, h->entity_jrnl_oid, h->entity_rel_loc, h->entity_jrnl_loc,
				   dependent ? &h->entity_stamp : NULL, snap, entity_attrs_mask(h), NULL))
		return false;
	if (unchanged(h->lookup_relid, h->lookup_jrnl_oid, h->lookup_rel_loc, h->lookup_jrnl_loc,
				  dependent ? &h->lookup_stamp : NULL, snap, 0, dlp))
		return true;
	UnlockRelationOid(h->entity_jrnl_oid, AccessShareLock);
	UnlockRelationOid(h->entity_relid, AccessShareLock);
	return false;
}

bool
sift_derived_list_granule_dependent(const SiftDerivedListPart *dlp, uint32 g)
{
	if (dlp != NULL && !dlp->deps_loaded)
		sift_derived_list_load_deps(unconstify(SiftDerivedListPart *, dlp));
	if (dlp->deps_v2_hdr != NULL && (dlp->deps_v2_hdr->flags & SIFT_LDEP_HDR_BYPASS_ONLY))
		return false;
	if (dlp->deps_v2_slots != NULL)
		return !(dlp->deps_v2_slots[g].flags & SIFT_LDEP_SLOT_BYPASS);
	return !(dlp->hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) &&
		(dlp->dependent == NULL || ((dlp->dependent[g / 8] >> (g % 8)) & 1));
}

static bool
fill_dirty_view(SiftLookupDirtyView *entry, const SiftListLookupResolved *r,
				Snapshot snap, const SiftDerivedListHdr *h)
{
	AttrNumber	key_att;
	SiftJournalDirty ent = {0};
	SiftJournalDirty lk = {0};
	uint32		spec_sig;
	uint64		spec64;

	if (!RelFileLocatorEquals(h->entity_rel_loc, r->heap[0]->rd_locator) ||
		!RelFileLocatorEquals(h->entity_jrnl_loc, r->journal[0]->rd_locator) ||
		!RelFileLocatorEquals(h->lookup_rel_loc, r->heap[1]->rd_locator) ||
		!RelFileLocatorEquals(h->lookup_jrnl_loc, r->journal[1]->rd_locator))
		return false;
	spec_sig = sift_lookup_spec_sig(h->lk_attr_attnum, h->lk_key_attnum[0], h->lk_key_attnum[1]);
	spec64 = sift_kj_make_spec(h->lk_attr_attnum, h->lk_key_attnum[0], h->lk_key_attnum[1]);
	if (OidIsValid(sift_f2_journal_key(r->heap[0], r->journal[0], &key_att)) && key_att == r->entity_pk &&
		sift_f2_journal_dirty(r->heap[0], r->journal[0], &h->entity_stamp, snap,
							  entity_attrs_mask(h), 0, 0, &ent) == SIFT_CONN_OK)
	{
		entry->entity_exact = ent.ok;
		entry->entity_unkeyed_add = ent.has_unkeyed_add;
		entry->entity_unchanged = ent.unchanged;
		entry->entity_ids = ent.keys;
		if (entry->entity_exact && !entry->entity_unchanged)
			for (uint32 i = 0; i < entry->entity_ids.n && entry->entity_bloom_union != UINT64_MAX; i++)
				entry->entity_bloom_union |= sift_lookup_bloom_mask((uint64) entry->entity_ids.keys[i]);
	}
	if (sift_f2_journal_dirty(r->heap[1], r->journal[1], &h->lookup_stamp, snap,
							  lookup_attrs_mask(h, NULL, NULL, r->where, r->qual), spec_sig, spec64, &lk) == SIFT_CONN_OK)
	{
		entry->lookup_exact = lk.ok && lk.map_exact;
		entry->lookup_unchanged = lk.unchanged;
		entry->map_hashes = lk.map_hashes;
		if (entry->lookup_exact && !entry->lookup_unchanged)
			for (uint32 i = 0; i < entry->map_hashes.n && entry->map_bloom_union != UINT64_MAX; i++)
				entry->map_bloom_union |= sift_lookup_bloom_mask((uint64) entry->map_hashes.keys[i]);
		sift_conn_keys_free(&lk.keys);
	}
	return true;
}

const SiftLookupDirtyView *
sift_derived_list_dirty_view_for_view(const SiftListLookupSource *source, int ncols,
									  const SiftDerivedListBuildView *view,
									  const SiftDerivedListHdr *h,
									  int *fk_out,
									  MemoryContext cx)
{
	SiftColSchema stored = *source->schema;
	SiftListLookupSource binding = *source;
	SiftListLookupResolved r = {0};
	SiftLookupDirtyView *entry;
	MemoryContext old;
	bool		ok;

	if (view == NULL || view->snapshot == NULL)
		return NULL;
	stored.ncols = ncols;
	binding.schema = &stored;
	old = MemoryContextSwitchTo(cx);
	if (sift_list_lookup_resolve(&binding, &r, false, view->stamps.journal) != SIFT_LOOKUP_OK)
	{
		MemoryContextSwitchTo(old);
		return NULL;
	}
	if (fk_out != NULL)
		*fk_out = r.fk;
	entry = palloc0_object(SiftLookupDirtyView);
	ok = fill_dirty_view(entry, &r, view->snapshot, h);
	sift_list_lookup_resolved_close(&r, AccessShareLock);
	MemoryContextSwitchTo(old);
	return ok ? entry : NULL;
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

	if (!RelFileLocatorEquals(h->entity_rel_loc, r->heap[0]->rd_locator) ||
		!RelFileLocatorEquals(h->entity_jrnl_loc, r->journal[0]->rd_locator) ||
		!RelFileLocatorEquals(h->lookup_rel_loc, r->heap[1]->rd_locator) ||
		!RelFileLocatorEquals(h->lookup_jrnl_loc, r->journal[1]->rd_locator))
		return NULL;
	memset(&dkey, 0, sizeof(dkey));
	dkey.entity_stamp = h->entity_stamp;
	dkey.lookup_stamp = h->lookup_stamp;
	if (cache->dirty_views != NULL)
	{
		entry = hash_search(cache->dirty_views, &dkey, HASH_FIND, &found);
		if (found)
			return entry;
	}
	if (!sift_validation_room(cache, SIFT_MEM_MAX_BLOCK))
		return NULL;
	if (cache->dirty_cx == NULL)
		cache->dirty_cx = sift_mem_allocset_create(cache->cx, "sift lookup dirty views");
	{
		const Size	budget = Min(Max((Size) (sift_mem_budget_bytes(
									 cache->validation != NULL ? SIFT_BUDGET_WORK_MEM : SIFT_BUDGET_MAINT_MEM, 1, 1) / 8),
									 (Size) (128 * 1024)), (Size) (8 * 1024 * 1024));

		if (cache->dirty_views != NULL && (cache->dirty_view_count >= 16 || cache->dirty_view_bytes >= budget))
		{
			MemoryContextReset(cache->dirty_cx);
			cache->dirty_views = NULL;
			cache->dirty_view_count = 0;
			cache->dirty_view_bytes = 0;
		}
	}
	if (cache->dirty_views == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(SiftLookupDirtyKey),.entrysize = sizeof(SiftLookupDirtyView),.hcxt = cache->dirty_cx};

		cache->dirty_views = hash_create("sift lookup dirty views", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	entry = hash_search(cache->dirty_views, &dkey, HASH_ENTER, &found);
	if (found)
		return entry;
	old = MemoryContextSwitchTo(cache->dirty_cx);
	memset((char *) entry + sizeof(dkey), 0, sizeof(*entry) - sizeof(dkey));
	(void) fill_dirty_view(entry, r, cache->snap, h);
	cache->dirty_view_count++;
	cache->dirty_view_bytes += sizeof(*entry) +
		(Size) (entry->entity_ids.n + entry->map_hashes.n) * sizeof(int64);
	MemoryContextSwitchTo(old);
	return entry;
}

bool
sift_derived_list_refs_match(const SiftDerivedListPart *dlp, uint32 g, SiftDerivedListCache *cache, bool *route_changed)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, derived_list_refs_match_visits, count));
	SiftDepsRefIter it;
	SiftDepsRefRec rec;
	const SiftLookupDirtyView *dirty;
	uint64		refs_off = 0;
	bool		corrupt = false;
	bool		skip_unlisted_fk;
	bool		skip_unlisted_map;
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
	skip_unlisted_map = dirty != NULL && dirty->entity_unchanged && dirty->lookup_exact;
	if (route_changed != NULL || skip_unlisted_map)
		spec_sig = sift_lookup_spec_sig(dlp->hdr.lk_attr_attnum, dlp->hdr.lk_key_attnum[0], dlp->hdr.lk_key_attnum[1]);
	if (dlp->deps_v2_slots != NULL)
	{
		const bool	pooled = dlp->deps_v2_hdr != NULL &&
			(dlp->deps_v2_hdr->flags & SIFT_LDEP_HDR_REFS_POOLED) != 0;

		sift_deps_ref_iter_init(&it, dlp->deps_v2_data + dlp->deps_v2_slots[g].refs_off,
								dlp->deps_v2_slots[g].refs_len, pooled, dlp->hdr.n_out,
								dlp->deps_pool_nstrings, dlp->deps_pool_offs, dlp->deps_pool_bytes);
	}
	else
		sift_deps_ref_iter_init(&it, dlp->ref_data + dlp->refs[g].off + refs_off,
								(uint32) (dlp->refs[g].len - refs_off), false, dlp->hdr.n_out,
								0, NULL, NULL);
	if (cache->entity_idx != NULL)
	{
		SiftDepsRefIter pit = it;
		int			cap = 64;
		int			nfks = 0;
		int64	   *fks = palloc_array(int64, cap);

		while (sift_deps_ref_iter_next(&pit, &rec, &corrupt))
		{
			if (skip_unlisted_fk && (!dirty->entity_unkeyed_add || rec.out_len[0] != PG_UINT32_MAX) &&
				!sift_conn_has(&dirty->entity_ids, rec.fk))
				continue;
			if (nfks == cap)
			{
				cap *= 2;
				fks = repalloc_array(fks, int64, cap);
			}
			fks[nfks++] = rec.fk;
		}
		if (corrupt)
		{
			pfree(fks);
			goto damaged;
		}
		sift_derived_cache_prefetch_fks(cache, fks, nfks, CurrentMemoryContext);
		pfree(fks);
	}
	while (sift_deps_ref_iter_next(&it, &rec, &corrupt))
	{
		SiftDerivedLookupKey key = {0};
		SiftDerivedLookupEntry scratch;
		SiftDerivedLookupEntry *entry = NULL;
		const SiftDerivedStr *attr;

		if (rec.key_len[0] == PG_UINT32_MAX || ((rec.key_len[1] == PG_UINT32_MAX) != (dlp->hdr.lk_key_attnum[1] == 0)))
			goto damaged;
		for (int i = 0; i < 2; i++)
			if (rec.key_len[i] != PG_UINT32_MAX)
			{
				key.p[i + 1] = rec.key[i];
				key.len[i + 1] = rec.key_len[i];
			}
		/* An unkeyed insert can fill a missing lookup, but cannot replace an existing unique entity. */
		if (skip_unlisted_fk && (!dirty->entity_unkeyed_add || rec.out_len[0] != PG_UINT32_MAX) &&
			!sift_conn_has(&dirty->entity_ids, rec.fk))
			continue;
		if (!sift_derived_cache_entity(cache, rec.fk, &attr))
			return false;
		if (attr)
		{
			key.p[0] = attr->data;
			key.len[0] = attr->len;
			if (skip_unlisted_map)
			{
				const int64 h_ref = (int64) sift_map_key_hash(spec_sig, key.p[0], key.len[0],
															  key.p[1], key.len[1], key.p[2], key.len[2]);

				if (!sift_conn_has(&dirty->map_hashes, h_ref))
					continue;
			}
			entry = sift_derived_cache_probe(cache, &key, &scratch);
			if (entry != NULL && entry->invalid)
				return false;
		}
		for (int i = 0; i < dlp->hdr.n_out; i++)
		{
			const SiftDerivedStr *out = entry != NULL ? entry->out[i] : NULL;

			if (rec.out_len[i] == PG_UINT32_MAX)
			{
				if (out != NULL)
					return false;
			}
			else
			{
				if (out == NULL || out->len != rec.out_len[i] || memcmp(out->data, rec.out[i], out->len) != 0)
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
	if (corrupt)
		goto damaged;
	return true;

damaged:
	SIFT_SEG_CORRUPT(dlp->source, dlp->part->hdr.part_gen, "A derived list granule reference is truncated.");
}

bool
sift_derived_list_slots_current(SiftDerivedListPart *lookup, uint32 first_slot, uint32 nslots, Relation base,
								const SiftColSchema *schema, Snapshot snap)
{
	Relation index = lookup->source;
	const SiftPreaggIndexOptions *options = (const SiftPreaggIndexOptions *) index->rd_options;
	const char *list = sift_list_lookup_option(index);
	SiftMemTracker validation;

	if (!lookup->deps_loaded)
		sift_derived_list_load_deps(lookup);
	if ((lookup->deps_v2_hdr != NULL && (lookup->deps_v2_hdr->flags & SIFT_LDEP_HDR_BYPASS_ONLY)) ||
		(lookup->dependent != NULL && pg_popcount((const char *) lookup->dependent, sift_derived_list_dependency_bytes(lookup->part->hdr.ngranules)) == 0))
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
		sift_derived_list_refs_current(lookup, first_slot, nslots, cache, false);

	if (cache)
		sift_derived_cache_close(cache, AccessShareLock);
	sift_mem_end(&validation);
	return ok;
}

bool
sift_derived_list_mvcc_ok(const SiftDerivedListPart *dlp, Snapshot snap)
{
	return mvcc_lock(dlp, snap, !(dlp->hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY));
}

bool
sift_derived_list_mvcc_bypass(const SiftDerivedListPart *dlp, Snapshot snap)
{
	const bool	has_v2 = dlp->deps_loaded ? dlp->deps_v2_slots != NULL :
		(!(dlp->hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) && sift_part_section(dlp->part, SEC_LOOKUP_DEPS) != NULL);

	return (dlp->dependent != NULL || has_v2) && mvcc_lock(dlp, snap, false);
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

	if (dlp->mvcc_cached)
		return;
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

static void
rdep_mark_dirty_keys(const SiftDerivedListPart *dlp, uint64 spec64, uint8 domain,
					 const int64 *keys, uint32 n, SiftRdepBmCtx *ctx)
{
	SIFT_LINEAR_WALK(key_w, n);

	for (uint32 i = 0; i < n; i++)
	{
		SIFT_WALK_STEP(key_w);
		if (domain == SIFT_RDEP_DOMAIN_LOOKUP_ENTITY)
			(void) sift_rdep_lookup_i64(dlp->rdep_data, dlp->rdep_len, domain, spec64,
										keys[i], sift_rdep_mark_bm, ctx);
		else
			(void) sift_rdep_lookup_hash(dlp->rdep_data, dlp->rdep_len, domain, spec64,
										 (uint64) keys[i], NULL, 0,
										 sift_rdep_mark_bm, ctx);
	}
}

bool
sift_lookup_rdep_dirty_granules(const SiftDerivedListPart *dlp, uint32 ng,
								const SiftLookupDirtyView *dirty,
								uint8 **dirty_bm_out, uint32 *nchanged_out)
{
	uint64		spec64;
	SiftRdepBmCtx ctx;

	*dirty_bm_out = NULL;
	*nchanged_out = 0;
	if (dlp == NULL || dlp->rdep_data == NULL || dirty == NULL || ng == 0)
		return false;
	if (!dirty->entity_unchanged && (!dirty->entity_exact || dirty->entity_unkeyed_add))
		return false;
	if (!dirty->lookup_unchanged && !dirty->lookup_exact)
		return false;
	spec64 = sift_kj_make_spec(dlp->hdr.lk_attr_attnum, dlp->hdr.lk_key_attnum[0], dlp->hdr.lk_key_attnum[1]);
	SIFT_PREAGG_STAT_ADD(rdep_payload_evals, 1);
	ctx = (SiftRdepBmCtx) {.bm = palloc0((ng + 7) / 8), .limit = ng, .nset = 0};
	(void) sift_rdep_lookup_i64(dlp->rdep_data, dlp->rdep_len,
								SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0,
								sift_rdep_mark_bm, &ctx);
	if (!dirty->entity_unchanged)
		rdep_mark_dirty_keys(dlp, spec64, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
							 dirty->entity_ids.keys, dirty->entity_ids.n, &ctx);
	if (!dirty->lookup_unchanged)
		rdep_mark_dirty_keys(dlp, spec64, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
							 dirty->map_hashes.keys, dirty->map_hashes.n, &ctx);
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

		(void) sift_lookup_rdep_dirty_granules(src, src->part->hdr.ngranules, dirty,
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

static bool
slot_current(const SiftDerivedListPart *src, uint32 g, SiftDerivedListCache *cache, bool require_same_route,
			 const uint8 *dirty_bm)
{
	bool		route_changed = false;
	bool		unchanged;

	if (dirty_bm != NULL && (dirty_bm[g >> 3] & (1U << (g & 7))) == 0)
	{
		SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		return true;
	}
	unchanged = !sift_derived_list_granule_dependent(src, g) ||
		sift_derived_list_refs_match(src, g, cache, require_same_route ? &route_changed : NULL);
	if (unchanged && !route_changed)
		SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
	MemoryContextReset(cache->scratch_cx);
	return unchanged && !route_changed;
}

bool
sift_lookup_refs_current_rdep(const SiftDerivedListPart *src,
							  uint32 first_slot, uint32 nslots,
							  SiftDerivedListCache *cache,
							  bool require_same_route)
{
	const uint32 ng = src->part->hdr.ngranules;
	uint8	   *dirty_bm;
	uint32		nchanged;
	bool		current = true;

	if ((uint64) first_slot + nslots > ng)
		return false;
	(void) sift_lookup_rdep_dirty_granules(src, ng, sift_derived_list_dirty_view(cache, &src->hdr), &dirty_bm, &nchanged);
	for (uint32 g = first_slot; current && g < first_slot + nslots; g++)
		current = slot_current(src, g, cache, require_same_route, dirty_bm);
	if (dirty_bm != NULL)
		pfree(dirty_bm);
	return current;
}

uint8 *
sift_derived_list_stale_slots(const SiftListLookupSource *source, int ncols, SiftDerivedListBuildView *view,
							  const SiftDerivedListPart *src, struct SiftJournalVerdict *verdict)
{
	const uint32 ng = src->part->hdr.ngranules;
	SiftDerivedListCache *cache;
	uint8	   *stale;
	uint8	   *dirty_bm;
	uint32		nchanged;

	if (view == NULL || view->snapshot == NULL || !sift_derived_list_matches_view(src, view))
		return NULL;
	stale = palloc0(ng / 8 + 1);
	if (sift_derived_list_stamps_current(verdict, src, view->snapshot))
		return stale;
	if ((cache = sift_derived_list_view_cache(source, ncols, view)) == NULL)
	{
		pfree(stale);
		return NULL;
	}
	(void) sift_lookup_rdep_dirty_granules(src, ng, sift_derived_list_dirty_view(cache, &src->hdr), &dirty_bm, &nchanged);
	for (uint32 g = 0; g < ng; g++)
		if (!slot_current(src, g, cache, true, dirty_bm))
			stale[g >> 3] |= 1U << (g & 7);
	if (dirty_bm != NULL)
		pfree(dirty_bm);
	return stale;
}

typedef struct SiftDerivedListViewPack
{
	SiftDerivedListStamps stamps;
	SiftDerivedListHdr header;
	Size		probe_bytes;
	Size		where_bytes;
} SiftDerivedListViewPack;

Size
sift_derived_list_view_pack_size(const SiftDerivedListBuildView *view)
{
	Size		where_bytes;

	if (view == NULL)
		return 0;
	where_bytes = view->where != NULL ? strlen(view->where) + 1 : 0;
	return add_size(sizeof(SiftDerivedListViewPack),
					add_size(view->probe_bytes, where_bytes));
}

void
sift_derived_list_view_pack(const SiftDerivedListBuildView *view, void *buf)
{
	SiftDerivedListViewPack meta;
	char	   *tail = (char *) buf + sizeof(meta);

	meta.stamps = view->stamps;
	meta.header = view->header;
	meta.probe_bytes = view->probe_bytes;
	meta.where_bytes = view->where != NULL ? strlen(view->where) + 1 : 0;
	memcpy(buf, &meta, sizeof(meta));
	if (meta.probe_bytes > 0)
		memcpy(tail, view->probe, meta.probe_bytes);
	if (meta.where_bytes > 0)
		memcpy(tail + meta.probe_bytes, view->where, meta.where_bytes);
}

SiftDerivedListBuildView *
sift_derived_list_view_unpack(const void *buf, Size len, Snapshot snapshot, MemoryContext cx)
{
	SiftDerivedListViewPack meta;
	const char *tail = (const char *) buf + sizeof(meta);
	SiftDerivedListBuildView *view;

	if (len == 0)
		return NULL;
	memcpy(&meta, buf, sizeof(meta));
	view = MemoryContextAllocZero(cx, sizeof(*view));
	view->snapshot = snapshot;
	view->stamps = meta.stamps;
	view->header = meta.header;
	if (meta.probe_bytes > 0)
		view->probe = (const SiftDerivedLookupProbe *) tail;
	view->probe_bytes = meta.probe_bytes;
	if (meta.where_bytes > 0)
		view->where = MemoryContextStrdup(cx, tail + meta.probe_bytes);
	view->cx = cx;
	return view;
}
