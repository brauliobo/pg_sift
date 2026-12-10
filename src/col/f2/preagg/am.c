#include "postgres.h"

#include "fmgr.h"
#include "utils/snapmgr.h"

#include "col/f2/preagg/am.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/journal.h"
#include "core/page_io.h"
#include "core/memtrack.h"

PG_FUNCTION_INFO_V1(sift_preagg_handler);

static const relopt_parse_elt preagg_relopt_tab[] = {
	SIFT_DERIVED_RELOPTS(SiftPreaggIndexOptions, common),
	{"measures", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, measures)},
	{"sketches", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, sketches)},
	{"unnest", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, unnest)},
	{"dims", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, dims)},
	{"list_lookup", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, list_lookup)},
	{"element_enum", RELOPT_TYPE_STRING, offsetof(SiftPreaggIndexOptions, element_enum)},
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
		add_enum_reloption(preagg_relopt_kind, "granularity", "Rollup granularity", granularity, SIFT_PREAGG_PART, NULL, ShareUpdateExclusiveLock);
	}
	return (bytea *) build_reloptions(opts, validate, preagg_relopt_kind, sizeof(SiftPreaggIndexOptions), preagg_relopt_tab, lengthof(preagg_relopt_tab));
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
preagg_parallel(const void *opaque)
{
	const SiftPreaggIndexSpec *spec = opaque;

	return spec->lookup.decl == NULL && spec->granularity != SIFT_PREAGG_GRANULE;
}

static bool
preagg_reuse(const SiftDerivedSourcePart *source, const SiftDerivedRecord *old)
{
	const SiftPartDesc *part = &source->part;

	return old != NULL && source->patched == ((old->link.flags & SIFT_DERIVED_SRC_PATCHED) != 0) && old->link.src_dv_gen == (part->dv_blk == InvalidBlockNumber ? 0 : part->dv_gen) &&
		((old->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) || old->link.src_ndead == part->ndead);
}

bool
sift_preagg_index_source_current(Relation index, const SiftDerivedRecord *old)
{
	const SiftPreaggIndexOptions *opt = (const SiftPreaggIndexOptions *) index->rd_options;
	SiftDerivedListPart lookup;
	MemoryContext cx, saved;
	SiftPart *part;
	const SiftSecDirEntry *sec;
	bool current;

	if (opt == NULL || opt->list_lookup == 0)
		return true;
	if (old->link.derived_gen == 0)
		return !(old->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg lookup stamp");
	saved = MemoryContextSwitchTo(cx);
	part = sift_part_open_desc(index, &old->part, sift_derived_part_id(index));
	sec = sift_part_section(part, SEC_DERIVED_LIST);
	if (sec == NULL || sec->len < sizeof(lookup.hdr))
		SIFT_CORRUPT(index, "A lookup preaggregate part has no list header.");
	sift_part_read_section_bytes(index, part, sec, 0, sizeof(lookup.hdr), &lookup.hdr);
	if (old->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD)
	{
		lookup.hdr.entity_stamp = old->lookup_stamp[0];
		lookup.hdr.lookup_stamp = old->lookup_stamp[1];
	}
	sift_f2_journal_flush();
	current = sift_derived_list_mvcc_ok(&lookup, ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot());
	if (current)
		sift_derived_list_unlock(&lookup);
	MemoryContextSwitchTo(saved);
	MemoryContextDelete(cx);
	return current;
}

static bool
preagg_refresh_needed(Relation index, const SiftDerivedLedger *previous)
{
	const SiftPreaggIndexOptions *opt = (const SiftPreaggIndexOptions *) index->rd_options;

	if (opt != NULL && opt->list_lookup != 0)
		for (int i = 0; i < previous->n; i++)
			if (!sift_preagg_index_source_current(index, &previous->records[i]))
				return true;
	return false;
}

static void
preagg_hash(Relation index, StringInfo out)
{
	const SiftPreaggIndexOptions *opts = (const SiftPreaggIndexOptions *) index->rd_options;

	appendStringInfo(out, " %d", sift_preagg_index_granularity(index));
	if (opts != NULL)
		for (int i = 3; i < lengthof(preagg_relopt_tab) - 1; i++)
		{
			const int off = *(const int *) ((const char *) opts + preagg_relopt_tab[i].offset);
			const char *value = off > 0 ? (const char *) opts + off : "";

			if (preagg_relopt_tab[i].offset != offsetof(SiftPreaggIndexOptions, element_enum) || off > 0)
				appendStringInfo(out, " %zu:%s", strlen(value), value);
		}
}

const SiftDerivedOps sift_preagg_derived_ops = {
	.kind = SIFT_AM_PREAGG,
	.options = preagg_reloptions,
	.include = true,
	.parallel = true,
	.base_error = sift_preagg_index_base_error,
	.allow_parallel = preagg_parallel,
	.prepare = sift_preagg_index_prepare,
	.build_part = sift_preagg_index_part,
	.reuse_part = preagg_reuse,
	.check_source = sift_preagg_index_source_current,
	.refresh_needed = preagg_refresh_needed,
	.merge_part = sift_preagg_index_merge,
	.finish = sift_preagg_index_finish,
	.hash_options = preagg_hash
};

Datum
sift_preagg_handler(PG_FUNCTION_ARGS)
{
	PG_RETURN_POINTER(sift_derived_routine(&sift_preagg_derived_ops));
}
