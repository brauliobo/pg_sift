#include "postgres.h"
#include "core/bounds.h"

#include "fmgr.h"
#include "access/relation.h"
#include "catalog/dependency.h"
#include "utils/lsyscache.h"
#include "core/depend.h"
#include "core/catalog.h"
#include "core/maint/sched.h"
#include "col/f2/lookup/build.h"
#include "miscadmin.h"
#include "utils/hsearch.h"
#include "utils/snapmgr.h"

#include "col/f2/preagg/am.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/del/delvec_delta.h"
#include "core/granule_rows.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/journal.h"
#include "core/page_io.h"
#include "core/memtrack.h"
#include "core/maint/vacuum.h"

PG_FUNCTION_INFO_V1(sift_preagg_handler);

static const relopt_parse_elt preagg_relopt_tab[] = {
	SIFT_DERIVED_RELOPTS(SiftPreaggIndexOptions, common),
	{"measures", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, measures)},
	{"sketches", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, sketches)},
	{"unnest", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, unnest)},
	{"dims", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, dims)},
	{"list_lookup", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, list_lookup)},
	{"element_enum", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, element_enum)},
	{"grouping_sets", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, grouping_sets)},
	{"granularity", RELOPT_TYPE_ENUM, offsetof(SiftPreaggIndexOptions, granularity)}
};

static void
validate_list_lookup(const char *value)
{
	if (value != NULL)
		(void) sift_list_lookup_parse(value, "");
}

static bytea *
preagg_reloptions(Datum opts, bool validate)
{
	static relopt_kind preagg_relopt_kind;
	static relopt_enum_elt_def granularity[] = {
		{"part", SIFT_PREAGG_PART}, {"granule", SIFT_PREAGG_GRANULE}, {"global", SIFT_PREAGG_GLOBAL}, {NULL, 0}
	};

	if (preagg_relopt_kind == 0)
	{
		preagg_relopt_kind = sift_derived_register_options();
		add_string_reloption(preagg_relopt_kind, "measures", "Aggregate measures", NULL, sift_preagg_validate_measures, ShareUpdateExclusiveLock);
		add_string_reloption(preagg_relopt_kind, "sketches", "Aggregate sketches", NULL, sift_preagg_validate_sketches, ShareUpdateExclusiveLock);
		add_string_reloption(preagg_relopt_kind, "unnest", "Shredded path to aggregate", NULL, sift_preagg_validate_unnest, ShareUpdateExclusiveLock);
		add_string_reloption(preagg_relopt_kind, "dims", "Additional dimensions", NULL, sift_preagg_validate_dims, ShareUpdateExclusiveLock);
		add_string_reloption(preagg_relopt_kind, "list_lookup", "List dimension lookup", NULL, validate_list_lookup, ShareUpdateExclusiveLock);
		add_string_reloption(preagg_relopt_kind, "element_enum", "Text element for filtered counts", NULL, NULL, ShareUpdateExclusiveLock);
		add_string_reloption(preagg_relopt_kind, "grouping_sets", "Grouping sets for multi-cube rollups", NULL, sift_preagg_validate_grouping_sets, ShareUpdateExclusiveLock);
		add_enum_reloption(preagg_relopt_kind, "granularity", "Rollup granularity", granularity, SIFT_PREAGG_PART, NULL, ShareUpdateExclusiveLock);
	}
	return sift_derived_parse_options(opts, validate, preagg_relopt_kind, sizeof(SiftPreaggIndexOptions), preagg_relopt_tab, lengthof(preagg_relopt_tab));
}

#ifdef SIFT_TESTING
extern const void *sift_preagg_test_reloptions(const relopt_parse_elt **tab, int *n);

const void *
sift_preagg_test_reloptions(const relopt_parse_elt **tab, int *n)
{
	*tab = preagg_relopt_tab;
	*n = lengthof(preagg_relopt_tab);
	return preagg_reloptions((Datum) 0, false);
}
#endif

SiftPreaggGranularity
sift_preagg_index_granularity(Relation index)
{
	const SiftPreaggIndexOptions *opt = (const SiftPreaggIndexOptions *) index->rd_options;

	return opt != NULL ? opt->granularity : SIFT_PREAGG_PART;
}

static bool
preagg_reuse(Relation index, const SiftDerivedSourcePart *source, const SiftDerivedRecord *old)
{
	const SiftPartDesc *part = &source->part;
	const bool has_dv = part->dv_blk != InvalidBlockNumber;
	const bool unsettled = has_dv && !(part->flags & SIFT_PART_FLAG_DV_SETTLED);
	const uint64 gen = has_dv ? part->dv_gen : 0;
	const uint64 ndead = unsettled ? 0 : (has_dv ? part->ndead : 0);

	if (old == NULL)
		return false;
	if ((old->link.flags & SIFT_DERIVED_SRC_PATCHED) != 0)
		return source->patched && sift_preagg_index_granularity(index) != SIFT_PREAGG_GRANULE;
	if (!source->patched && (old->link.flags & SIFT_DERIVED_BATCH_CD) != 0)
		return false;
	if (old->link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS))
		return old->link.src_dv_gen == gen &&
			unsettled == ((old->link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0);
	/* ndead stays 0 until the vector settles, so an open snapshot does not rebuild the part. */
	return old->link.src_dv_gen == gen && old->link.src_ndead == ndead &&
		unsettled == ((old->link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0);
}

SiftDv *
sift_preagg_packed_dv(Relation index, const SiftDerivedRecord *record, const SiftPart *part,
					 uint32 ng, uint64 rows, const SiftGranuleDesc *dir)
{
	uint64		len;
	const SiftDvHeaderData *hdr = sift_part_read_section(index, part, SEC_DELVEC, &len);
	SiftDvHorizon hz;
	const char *why;
	SiftDv	   *dv;
	uint64		dead = 0;
	const uint16 allowed = SIFT_DV_FLAG_ALL_SETTLED | SIFT_DV_FLAG_HAS_XMAX |
		SIFT_DV_FLAG_SINGLE_XMAX | SIFT_DV_FLAG_RLE_XMAX | SIFT_DV_FLAG_HAS_COV;

	const bool	batch_dv = (record->link.flags & SIFT_DERIVED_BATCH_DV) != 0;

	if (record->link.flags & SIFT_DERIVED_UNSETTLED_DV)
	{
		if (hdr != NULL)
			SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "The packed pre-aggregate stores an unsettled deletion vector.");
		return NULL;
	}
	if (hdr == NULL && (batch_dv || (record->link.src_dv_gen == 0 && record->link.src_ndead == 0)))
		return NULL;
	if (hdr == NULL || len < sizeof(*hdr) || len > PG_UINT32_MAX ||
		hdr->part_gen != record->link.src_gen || hdr->dv_gen == 0 ||
		(batch_dv ? hdr->dv_gen > record->link.src_dv_gen : hdr->dv_gen != record->link.src_dv_gen) ||
		hdr->ngranules != ng || hdr->ndirty_granules > hdr->ngranules ||
		(batch_dv ? (hdr->ndead_total == 0 || hdr->ndead_total > record->link.src_ndead) :
		 hdr->ndead_total != record->link.src_ndead) ||
		hdr->ndead_total > rows ||
		!(hdr->flags & SIFT_DV_FLAG_ALL_SETTLED) || (hdr->flags & ~allowed))
		SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "The packed pre-aggregate has an invalid deletion vector header.");
	sift_dvd_horizon_open(&hz);
	{
		uint32		grow = part->hdr.granule_rows;

		if (grow < 1 || grow > SIFT_GRANULE_ROWS)
			grow = (uint32) sift_f2_granule_rows();
		dv = sift_dvd_deserialize_packed((const char *) hdr, len, rows, grow, dir, &hz.ops, &why);
	}
	if (dv == NULL)
		SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "The packed pre-aggregate has an invalid deletion vector: %s.", why);
	for (int i = 0; i < dv->ndirty; i++)
		dead += dv->gran[i].ndead;
	if (dead != hdr->ndead_total)
		SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "The packed pre-aggregate deletion vector has an inconsistent row count.");
	pfree((void *) hdr);
	return dv;
}

bool
sift_preagg_dv_slice(const SiftDv *dv, uint32 start, uint32 ng, SiftDv *out, SiftDvGran **grans_out)
{
	const uint32 stop = start + ng;
	int			ndirty = 0;
	SiftDvGran *grans;

	if (dv == NULL)
		return false;
	for (int i = 0; i < dv->ndirty; i++)
		if (dv->gran[i].granule_id >= start && dv->gran[i].granule_id < stop && dv->gran[i].ndead > 0)
			ndirty++;
	if (ndirty == 0)
		return false;
	grans = palloc_array(SiftDvGran, ndirty);
	ndirty = 0;
	for (int i = 0; i < dv->ndirty; i++)
		if (dv->gran[i].granule_id >= start && dv->gran[i].granule_id < stop && dv->gran[i].ndead > 0)
		{
			grans[ndirty] = dv->gran[i];
			grans[ndirty].granule_id -= start;
			ndirty++;
		}
	*out = *dv;
	out->ngranules = ng;
	out->ndirty = ndirty;
	out->gran = grans;
	*grans_out = grans;
	return true;
}

typedef struct JournalKey
{
	Snapshot snapshot;
	uint64 completions;
	CommandId cid;
	char stamps[offsetof(SiftDerivedListHdr, fk_leaf)];
} JournalKey;

typedef struct JournalEntry
{
	JournalKey key;
	bool current;
} JournalEntry;

typedef struct SiftJournalVerdict
{
	HTAB *entries;
	bool lookup_certified;
	SiftConnStamp certified_lookup[2];
} SiftJournalVerdict;

SiftJournalVerdict *
sift_preagg_verdict(Relation index)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, preagg_verdict_visits, count));
	const SiftPreaggIndexOptions *opt = (const SiftPreaggIndexOptions *) index->rd_options;

	HASHCTL ctl = {.keysize = sizeof(JournalKey),.entrysize = sizeof(JournalEntry),.hcxt = CurrentMemoryContext};
	SiftJournalVerdict *cache;

	if (!opt || !opt->list_lookup)
		return NULL;
	cache = palloc0_object(SiftJournalVerdict);
	cache->entries = hash_create("sift lookup verdicts", 8, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	return cache;
}

void
sift_preagg_verdict_certify(SiftJournalVerdict *verdict, bool certified, const SiftConnStamp stamps[2])
{
	if (verdict == NULL)
		return;
	verdict->lookup_certified = certified;
	if (certified)
		memcpy(verdict->certified_lookup, stamps, sizeof(verdict->certified_lookup));
}

bool
sift_derived_list_stamps_current(SiftJournalVerdict *verdict, const SiftDerivedListPart *lookup, Snapshot snap)
{
	JournalKey key;
	JournalEntry *entry;
	bool found;

	memset(&key, 0, sizeof(key));
	key.snapshot = snap;
	key.completions = snap->snapXactCompletionCount;
	key.cid = snap->curcid;
	memcpy(key.stamps, &lookup->hdr, sizeof(key.stamps));
	entry = hash_search(verdict->entries, &key, HASH_ENTER, &found);
	if (!found)
	{
		if (!IsParallelWorker())
			sift_f2_journal_flush();
		entry->current = sift_derived_list_mvcc_ok(lookup, snap);
		if (entry->current)
			sift_derived_list_unlock(lookup);
	}
	return entry->current;
}

bool
sift_preagg_index_source_current(Relation index, const SiftDerivedBase *base, const SiftDerivedRecord *old, SiftJournalVerdict *verdict)
{
	sift_phase_visit(sift_resource_id(col_derived_inputs, source_current_visits, count));
	const SiftPreaggIndexOptions *opt = (const SiftPreaggIndexOptions *) index->rd_options;
	SiftDerivedListPart lookup;
	MemoryContext cx, saved;
	SiftPart *part;
	const SiftSecDirEntry *sec;
	bool current;

	if (opt == NULL || opt->list_lookup == 0)
		return true;
	Snapshot snap = sift_vacuum_maint_snap(false);

	if (!snap)
		return false;
	if (old->link.derived_gen == 0)
		return (old->link.flags & SIFT_DERIVED_SRC_PATCHED) != 0;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg lookup stamp");
	saved = MemoryContextSwitchTo(cx);
	part = sift_part_open_desc(index, &old->part, sift_derived_part_id(index));
	sec = sift_part_section(part, SEC_DERIVED_LIST);
	if (sec == NULL)
		SIFT_CORRUPT(index, "A lookup preaggregate part has no list header.");
	sift_part_read_section_prefix(index, part, sec, sizeof(lookup.hdr), &lookup.hdr);
	if (verdict != NULL && verdict->lookup_certified)
	{
		lookup.hdr.entity_stamp = verdict->certified_lookup[0];
		lookup.hdr.lookup_stamp = verdict->certified_lookup[1];
	}
	else if (old->link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS))
	{
		lookup.hdr.entity_stamp = old->lookup_stamp[0];
		lookup.hdr.lookup_stamp = old->lookup_stamp[1];
	}
	current = sift_derived_list_stamps_current(verdict, &lookup, snap);
	if (!current && ((lookup.hdr.flags & SIFT_DERIVED_LIST_REFS) || sift_part_section(part, SEC_LOOKUP_DEPS) != NULL) && base != NULL)
	{
		SiftDerivedListPart *dlp = sift_derived_list_open(index, part);
		if (sift_derived_list_mvcc_bypass(dlp, snap))
		{
			current = sift_derived_list_slots_current(dlp, part->hdr.ngranules, base->rel, base->store->schema, snap);
			if (current)
				SIFT_PREAGG_STAT_ADD(lookup_exact_matches, part->hdr.ngranules);
			sift_derived_list_unlock(dlp);
		}
		sift_derived_list_close(dlp);
	}
	MemoryContextSwitchTo(saved);
	MemoryContextDelete(cx);
	return current;
}

static bool
base_part_deps_pruned(const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
					  const SiftDerivedSourcePart *source, const SiftDerivedLedger *ledger,
					  SiftDerivedListBuildView *view)
{
	SiftDerivedListCache *cache;
	SiftDerivedListHdr hdr;
	const SiftLookupDirtyView *dirty;
	SiftPart   *bpart;
	const SiftColRemap *remap;
	int			fk_phys;
	bool		pruned;

	if (base == NULL || !ledger->lookup_certified || view == NULL || view->snapshot == NULL || view->cache_failed)
		return false;
	if (view->cache != NULL && view->cache->ncols == spec->plan.ncols)
		cache = view->cache;
	else
	{
		cache = sift_derived_cache_open(&spec->lookup, spec->plan.ncols, view, NULL,
										view->cx ? view->cx : CurrentMemoryContext, NULL);
		if (cache == NULL)
		{
			view->cache_failed = true;
			return false;
		}
		if (view->cache == NULL)
			view->cache = cache;
	}
	hdr = cache->h;
	hdr.entity_stamp = ledger->certified_lookup[0];
	hdr.lookup_stamp = ledger->certified_lookup[1];
	dirty = sift_derived_list_dirty_view(cache, &hdr);
	if (dirty == NULL || !dirty->lookup_unchanged || !dirty->entity_exact || dirty->entity_unkeyed_add)
		return false;
	if (dirty->entity_ids.n == 0)
		return true;
	bpart = sift_part_open_desc(base->rel, &source->part, source->part_id);
	remap = base->store->host->build_col_remap != NULL ?
		base->store->host->build_col_remap(base->store, base->rel, bpart, CurrentMemoryContext) : NULL;
	fk_phys = remap != NULL ? remap->phys[cache->r.fk] : cache->r.fk;
	pruned = sift_deps_base_part_pruned(base->rel, bpart, fk_phys, dirty);
	return pruned;
}

static bool
validate_part_records(Relation index, const SiftPreaggIndexSpec *spec,
					  const SiftDerivedSourcePart *source, SiftDerivedBuild *build,
					  bool base_pruned)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, validate_part_records_visits, count));
	const SiftDerivedLedger *ledger = build->previous;
	const uint64 gen = source->part.part_gen;
	uint32		covered = 0;
	int			pos = sift_derived_lower(ledger, gen);
	SiftDerivedRecord record;

	while (sift_derived_next_record(ledger, gen, &pos, &record))
	{
		bool		current;

		if (record.granule != covered || source->patched || (record.link.flags & SIFT_DERIVED_BATCH_CD) ||
			!preagg_reuse(index, source, &record) || !record.link.derived_gen)
			return false;
		if (base_pruned)
		{
			SIFT_PREAGG_STAT_ADD(lookup_exact_matches, sift_derived_granule_span(&record));
			covered += sift_derived_granule_span(&record);
			continue;
		}
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup validation");
		MemoryContext saved = MemoryContextSwitchTo(cx);
		SiftPart   *part = sift_part_open_desc(index, &record.part, SIFT_DERIVED_PART_ID);
		SiftDerivedListPart *dlp = sift_derived_list_open(index, part);
		bool		stamps_current;

		if (dlp == NULL)
			SIFT_CORRUPT(index, "A lookup preaggregate part has no list header.");
		sift_derived_apply_lookup_cert(ledger, &record, &dlp->hdr.entity_stamp, &dlp->hdr.lookup_stamp);
		current = sift_derived_list_part_current(&spec->lookup, spec->plan.ncols, build->lookup_view, dlp, ledger->verdict, &stamps_current);
		sift_derived_list_close(dlp);
		MemoryContextSwitchTo(saved);
		MemoryContextDelete(cx);
		if (!current)
			return false;
		covered += sift_derived_granule_span(&record);
	}
	return covered == source->part.ngranules;
}

bool
sift_preagg_validate_lookup(Relation index, const SiftDerivedBase *base, const SiftPreaggIndexSpec *spec,
							const SiftDerivedSourcePart *source, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, preagg_validate_lookup_visits, count));
	MemoryContext pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift lookup base prune");
	MemoryContext saved = MemoryContextSwitchTo(pcx);
	bool		base_pruned = base_part_deps_pruned(base, spec, source, build->previous, build->lookup_view);

	MemoryContextSwitchTo(saved);
	MemoryContextDelete(pcx);
	return validate_part_records(index, spec, source, build, base_pruned);
}

void
sift_preagg_request_lookup(Relation journal)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, preagg_request_lookup_visits, count));
	SiftDependScan scan;
	SiftDependEdge edge;

	sift_depend_scan_begin(&scan, RelationRelationId, RelationGetRelid(journal), true);
	while (sift_depend_scan_next(&scan, &edge))
	{
		if (edge.deptype != DEPENDENCY_NORMAL || edge.subid || edge.rel_subid ||
			sift_derived_kind(sift_relid_relam(edge.rel)) != SIFT_AM_PREAGG)
			continue;
		Relation index = try_relation_open(edge.rel, AccessShareLock);

		if (index == NULL)
			continue;
		if (index->rd_index->indrelid != journal->rd_index->indrelid && index->rd_index->indisvalid &&
			index->rd_index->indisready && sift_list_lookup_option(index) != NULL &&
			sift_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC)
		{
			sift_maint_rel_obs_note_trigger(MyDatabaseId, edge.rel, SIFT_DTRIG_LOOKUP_JOURNAL);
			sift_derived_request(index);
		}
		relation_close(index, AccessShareLock);
	}
	sift_depend_scan_end(&scan);
}

static void
preagg_hash(Relation index, StringInfo out)
{
	const SiftPreaggIndexOptions *opts = (const SiftPreaggIndexOptions *) index->rd_options;

	appendStringInfo(out, " %d", sift_preagg_index_granularity(index));
	if (opts != NULL)
		for (int i = 0; i < lengthof(preagg_relopt_tab); i++)
		{
			if (preagg_relopt_tab[i].offset < sizeof(SiftDerivedOptions) || preagg_relopt_tab[i].opttype != RELOPT_TYPE_STRING)
				continue;
			const int off = *(const int *) ((const char *) opts + preagg_relopt_tab[i].offset);
			const char *value = off > 0 ? (const char *) opts + off : "";

			if ((preagg_relopt_tab[i].offset != offsetof(SiftPreaggIndexOptions, element_enum) &&
				 preagg_relopt_tab[i].offset != offsetof(SiftPreaggIndexOptions, grouping_sets)) || off > 0)
				appendStringInfo(out, " %zu:%s", strlen(value), value);
		}
}

const SiftDerivedOps sift_preagg_derived_ops = {
	.kind = SIFT_AM_PREAGG,
	.options = preagg_reloptions,
	.include = true,
	.parallel = true,
	.base_error = sift_preagg_index_base_error,
	.prepare = sift_preagg_index_prepare,
	.build_part = sift_preagg_index_part,
	.reuse_part = preagg_reuse,
	.check_source = sift_preagg_index_source_current,
	.merge_part = sift_preagg_index_merge,
	.finish = sift_preagg_index_finish,
	.hash_options = preagg_hash
};

Datum
sift_preagg_handler(PG_FUNCTION_ARGS)
{
	PG_RETURN_POINTER(sift_derived_routine(&sift_preagg_derived_ops));
}
