#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "catalog/index.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "utils/acl.h"
#include "utils/lsyscache.h"

#include "col/f2/derived/proj.h"
#include "col/f2/f2.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/scope.h"
#include "core/check.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/page_io.h"
#include "core/sql/inspect_ops.h"

static const char *
derived_state(Relation heap, Relation rel, Relation index, const SiftDerivedLinkHeader *header)
{
	SiftDerivedBase base = sift_derived_bound(heap, index, rel);
	const char *state;

	if (base.rel == NULL)
		state = "detached";
	else
	{
		SiftDerivedLinkHeader identity = sift_derived_identity(&base, index);

		if (header->derived_state == 0 && sift_derived_async_build(index))
			state = "building";
		else if (!sift_derived_same_base(header, &identity) || header->derived_state == SIFT_DERIVED_STALE)
			state = "stale";
		else if (header->derived_state == SIFT_DERIVED_READY)
			state = "ready";
		else
			state = "building";
	}
	return state;
}

void
sift_derived_status(StatusRow *row, Relation heap, Relation base, Relation index)
{
	bool        guarded = sift_horizon_read_guard(index);
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLedger ledger;

	sift_derived_ledger_read(index, &meta, &ledger, true);
	sift_horizon_read_unguard(index, guarded);
	put(row, ST_FORMAT_MAJOR, Int16GetDatum(meta.common.format_major));
	put(row, ST_FORMAT_MINOR, Int16GetDatum(meta.common.format_minor));
	put_text(row, ST_FORMAT_NOTE, "Format 2.1 derived index");
	put_text(row, ST_STATE, meta.failures_consec > 0 ? "failing" : derived_state(heap, base, index, &ledger.header));
	put_i64(row, ST_LIVE_ROWS, ledger.header.total_linked_rows);
	put_i64(row, ST_DATA_BYTES, ledger.header.total_derived_bytes);
	put_i64(row, ST_DIRTY_ROWS, 0);
	put_i64(row, ST_DEAD_ROWS, 0);
	put_i32(row, ST_MAINT_FAILURES, meta.failures_consec);
	put_ts(row, ST_LAST_MAINT_AT, meta.maint_ok_at);
}

static void
check_storage(void *arg)
{
	Relation    index = arg;
	bool        guarded = sift_horizon_read_guard(index);
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLedger ledger;
	uint64      rows = 0;
	uint64      bytes = 0;

	sift_derived_ledger_read(index, &meta, &ledger, false);
	for (int i = 0; i < ledger.n; i++)
	{
		const SiftDerivedRecord *r = &ledger.records[i];
		SiftPart   *part;
		int         n;

		CHECK_FOR_INTERRUPTS();
		if (r->link.derived_gen == 0)
			continue;
		part = sift_part_open_desc(index, &r->part, sift_derived_part_id(index));
		if ((r->part.flags & SIFT_PART_FLAG_SCOPE) != 0)
		{
			SiftScopeMeta scope;

			if (!sift_f2_scope_open_part(index, part, &scope, 0))
				SIFT_CORRUPT(index, "The scope summary of the derived index is damaged.");
			sift_scope_meta_close(&scope);
		}
		else if (sift_derived_kind(index->rd_rel->relam) == SIFT_AM_PREAGG)
		{
			SiftPreaggPart *pa = sift_preagg_part_open(index, part);
			SiftDerivedListPart *lookup = sift_derived_list_open(index, part);

			if (lookup != NULL)
				pa = lookup->preagg;

			if (pa == NULL)
				SIFT_CORRUPT(index, "A derived preaggregate part has no aggregate section.");
			for (int c = 0; c < pa->hdr.ncubes; c++)
				for (uint32 g = 0; g < pa->hdr.ngranules; g++)
				{
					SiftPreaggGran gran;

					sift_preagg_gran_read(index, pa, c, g, &gran);
					pfree(gran.cells);
				}
			if (lookup != NULL)
				sift_derived_list_close(lookup);
			sift_part_dicts_verify(index, part);
		}
		else
			(void) sift_part_granule_dir(index, part);
		(void) sift_part_blocks(part, &n);
		if (r->link.src_gen != SIFT_DERIVED_GLOBAL_GEN)
			rows += r->part.nrows;
		bytes += r->part.nbytes;
	}
	if (rows != ledger.header.total_linked_rows || rows != meta.total_rows ||
		bytes != ledger.header.total_derived_bytes || bytes != meta.total_bytes)
		SIFT_CORRUPT(index, "The derived link ledger totals do not agree with its parts.");
	sift_horizon_read_unguard(index, guarded);
}

static void
check_fsm(void *arg)
{
	(void) sift_fsm_check(arg);
}

static void
check_blocks(void *arg)
{
	sift_f2_check_blocks(arg);
}

void
sift_derived_check(SiftCheck *ck, Oid indexoid)
{
	Relation    heap = table_open(IndexGetRelation(indexoid, false), AccessShareLock);
	Relation    index;

	sift_inspect_maintain_table_acl(heap);
	sift_refuse_partitioned_index(get_rel_relkind(indexoid) == RELKIND_PARTITIONED_INDEX, get_rel_name(indexoid));
	index = index_open(indexoid, AccessShareLock);
	sift_inspect_require_ready(index);
	if (sift_check_step(ck, SIFT_CHECK_WHOLE, check_fsm, index) &&
		sift_check_step(ck, SIFT_CHECK_WHOLE, check_storage, index))
		(void) sift_check_step(ck, SIFT_CHECK_WHOLE, check_blocks, index);
	index_close(index, AccessShareLock);
	table_close(heap, AccessShareLock);
}
