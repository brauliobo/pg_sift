#include "postgres.h"

#include "access/skey.h"
#include "access/xact.h"
#include "nodes/nodeFuncs.h"
#include "utils/hsearch.h"
#include "utils/inval.h"

#ifdef SIFT_TESTING
#include "fmgr.h"
#endif

#include "agg/cost/derived_preagg.h"
#include "agg/qual/qual.h"
#include "agg/refuse.h"
#include "col/am/preds.h"
#include "col/api/rel.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/preagg/am.h"
#include "col/f2/scan/int.h"
#include "col/f2/store/scan.h"
#include "core/horizon.h"

static bool
constant_scan_quals(const List *quals)
{
	foreach_ptr(Node, qual, quals)
	{
		if (IsA(qual, NullTest))
			continue;
		if (IsA(qual, OpExpr) && IsA(lsecond(castNode(OpExpr, qual)->args), Const))
			continue;
		if (IsA(qual, ScalarArrayOpExpr) && IsA(lsecond(castNode(ScalarArrayOpExpr, qual)->args), Const))
			continue;
		return false;
	}
	return true;
}

SiftStoreQuals
sift_agg_preagg_scan_preds(Relation base, const ScanKeyData *keys, int nkeys)
{
	ColKeys cols = sift_f2_scan_col_keys(base);
	SiftStoreQuals quals = {.possible = true};

	/* check-memory: allow the scan keys of one statement and their shape lanes */
	quals.preds = palloc_array(SiftColPred, (Size) nkeys * (1 + SIFT_COL_SHAPE_PREDS));
	quals.possible = sift_col_key_preds(keys, nkeys, &cols, quals.preds);
	quals.recheck = cols.recheck;
	quals.npreds = quals.possible ? sift_col_preds_keep(quals.preds, nkeys) : 0;
	return quals;
}

static bool
bindable_quals(Relation index, Relation base, const SiftF2Store *store, const SiftAggSpec *spec,
			   const SiftPreaggIndexSpec *definition)
{
	SiftStoreQuals quals = {.possible = true};
	SiftColPred *preds = NULL;
	int			npreds = 0;

	if (!spec->derived_quals_implied && (spec->indexqual != NIL || spec->jsonqual != NIL))
	{
		if (!constant_scan_quals(spec->indexqual))
			return false;
		if (spec->is_table)
			sift_f2_store_compile_quals(base, store, spec->indexqual, spec->jsonqual, CurrentMemoryContext, &quals);
		else
		{
			ScanKey keys;
			int nkeys, nrt;
			IndexRuntimeKeyInfo *runtime;

			sift_agg_qual_scankeys(NULL, spec->jsonqual, base, spec->indexqual, 0, &keys, &nkeys, &runtime, &nrt);
			quals = sift_agg_preagg_scan_preds(base, keys, nkeys);
		}
	}
	if (!quals.possible || quals.recheck)
		return false;
	preds = quals.preds;
	npreds = quals.npreds;
	if (npreds > 0 && RelationGetIndexPredicate(index) != NIL)
	{
		SiftPreaggStored tmp = {.index = index};
		Bitmapset  *implied = sift_preagg_stored_implied_preds(&tmp, base, store->schema, preds, npreds);

		if (implied != NULL)
		{
			SiftColPred *kept = palloc_array(SiftColPred, npreds);
			int			nkept = 0;

			for (int k = 0; k < npreds; k++)
				if (!bms_is_member(k, implied))
					kept[nkept++] = preds[k];
			preds = kept;
			npreds = nkept;
			bms_free(implied);
		}
	}
	return sift_agg_preagg_matches(spec, base, store, &definition->plan, preds, npreds,
								   definition->granularity == SIFT_PREAGG_GRANULE);
}

typedef struct PreaggCostMemo
{
	Oid index;
	Oid base;
	uint64 inval;
	CommandId cid;
	uint64 linked_rows;
	uint64 bytes;
	bool ready;
	const SiftPreaggIndexSpec *definition;
} PreaggCostMemo;

#ifdef SIFT_TESTING
static uint64 header_reads;

PG_FUNCTION_INFO_V1(sift_test_derived_cost_header_reads);
Datum
sift_test_derived_cost_header_reads(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64(header_reads);
}
#endif

#define DERIVED_HDR_CACHE_SIZE	32

typedef struct DerivedHdrCacheEntry
{
	RelFileLocator locator;
	BlockNumber link_blk;
	uint32		nlinks;
	uint64		link_gen;
	SiftDerivedLinkHeader header;
	bool		valid;
} DerivedHdrCacheEntry;

static bool
cached_derived_header(Relation index, const SiftColMetaPageData *meta, SiftDerivedLinkHeader *out)
{
	static DerivedHdrCacheEntry ring[DERIVED_HDR_CACHE_SIZE];
	static int	next_slot;
	SiftDerivedLedger ledger;

	for (int i = 0; i < DERIVED_HDR_CACHE_SIZE; i++)
		if (ring[i].valid && ring[i].link_blk == meta->derived_link_blk &&
			ring[i].nlinks == meta->nderived_links && ring[i].link_gen == meta->derived_link_gen &&
			RelFileLocatorEquals(ring[i].locator, index->rd_locator))
		{
			*out = ring[i].header;
			return true;
		}
	sift_derived_ledger_read(index, meta, &ledger, true);
	*out = ledger.header;
	for (int i = 0; i < DERIVED_HDR_CACHE_SIZE; i++)
		if (ring[i].valid && RelFileLocatorEquals(ring[i].locator, index->rd_locator))
		{
			ring[i].link_blk = meta->derived_link_blk;
			ring[i].nlinks = meta->nderived_links;
			ring[i].link_gen = meta->derived_link_gen;
			ring[i].header = ledger.header;
			return false;
		}
	ring[next_slot] = (DerivedHdrCacheEntry) {
		.locator = index->rd_locator,
		.link_blk = meta->derived_link_blk,
		.nlinks = meta->nderived_links,
		.link_gen = meta->derived_link_gen,
		.header = ledger.header,
		.valid = true
	};
	next_slot = (next_slot + 1) % DERIVED_HDR_CACHE_SIZE;
	return false;
}

static void
read_cost_facts(PreaggCostMemo *facts, Relation heap, Relation index, Relation base)
{
	const bool guarded = sift_horizon_read_guard(index);
	const SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLinkHeader header;

#ifdef SIFT_TESTING
	header_reads++;
#endif
	cached_derived_header(index, &meta, &header);
	sift_horizon_read_unguard(index, guarded);
	const SiftDerivedBase binding = sift_derived_bound(heap, index, base);
	const SiftDerivedLinkHeader identity = sift_derived_identity(&binding, index);

	facts->ready = binding.rel != NULL && header.derived_state == SIFT_DERIVED_READY &&
		header.total_linked_rows != 0 && sift_derived_same_base(&header, &identity);
	facts->definition = NULL;
	if (facts->ready)
	{
		uint64 global_derived_bytes = 0;

		for (int i = 0; i < lengthof(header.global_derived_bytes); i++)
			global_derived_bytes |= (uint64) header.global_derived_bytes[i] << (8 * i);

		facts->linked_rows = header.total_linked_rows;
		facts->bytes = global_derived_bytes > 0 ? global_derived_bytes : header.total_derived_bytes;
		facts->definition = sift_preagg_index_prepare(heap, index, &binding, false);
	}
	else
		sift_derived_note_unusable(index, &binding, &header, "sift_preagg");
}

static const PreaggCostMemo *
cost_facts(Relation heap, Relation index, Relation base, PreaggCostMemo *local)
{
	static HTAB *indexes;
	static uint64 epoch;
	uint64 plan;
	MemoryContext cx = sift_col_plan_memo(&plan);
	const Oid indexoid = RelationGetRelid(index), baseoid = RelationGetRelid(base);
	const uint64 inval = SharedInvalidMessageCounter;
	const CommandId cid = GetCurrentCommandId(false);
	bool found = false;
	PreaggCostMemo *entry = local;

	if (cx != NULL)
	{
		if (epoch != plan)
		{
			HASHCTL ctl = {.keysize = sizeof(Oid),.entrysize = sizeof(PreaggCostMemo),.hcxt = cx};

			indexes = hash_create("sift planning preagg definitions", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
			epoch = plan;
		}
		entry = hash_search(indexes, &indexoid, HASH_ENTER, &found);
	}
	if (!found || entry->base != baseoid || entry->inval != inval || entry->cid != cid)
	{
		MemoryContext old = MemoryContextSwitchTo(cx != NULL ? cx : CurrentMemoryContext);

		read_cost_facts(entry, heap, index, base);
		entry->base = baseoid;
		entry->inval = inval;
		entry->cid = cid;
		MemoryContextSwitchTo(old);
	}
	return entry;
}

bool
sift_agg_derived_preagg_lookup_ready(Relation heap, Relation index, Relation base, const SiftPreaggIndexSpec **def_out)
{
	PreaggCostMemo local = {0};
	const PreaggCostMemo *facts = cost_facts(heap, index, base, &local);

	if (def_out != NULL)
		*def_out = facts->definition;
	return facts->ready && facts->definition != NULL;
}

SiftDerivedPreaggCost
sift_agg_derived_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows, double selectivity)
{
	PreaggCostMemo local = {0};
	const PreaggCostMemo *facts = cost_facts(heap, index, base, &local);
	const SiftPreaggIndexSpec *definition = facts->definition;
	SiftDerivedPreaggCost cost = {.rows = rows};

	if (!facts->ready)
		return cost;
	if (definition != NULL && bindable_quals(index, base, sift_f2_store_open(base), spec, definition))
	{
		const double covered = Min(rows, (double) facts->linked_rows);
		uint64      bytes = facts->bytes;
		const Size cell = sift_pag_cell_size(&definition->plan.cube[0]);

		if (IsolationIsSerializable() && definition->granularity != SIFT_PREAGG_GRANULE)
		{
			sift_agg_arm_refused_by("sift_preagg", AGG_REFUSE_SERIALIZABLE, RelationGetRelationName(index));
			return cost;
		}
		if (definition->granularity == SIFT_PREAGG_GLOBAL)

			cost.rows = rows - covered + Min(covered, Max(1.0, (double) bytes / BLCKSZ));
		else
		{
			if (definition->granularity == SIFT_PREAGG_GRANULE)
				bytes *= selectivity;
			cost.rows = rows - covered + Min(covered, Max(groups, (double) bytes / cell));
		}
		/* Compare eligible summaries in common units so wider cells do not make their I/O cheaper. */
		cost.rank = rows - covered + (double) bytes / sizeof(SiftPreaggGroupHdr);
		if (cost.rows >= rows)
			sift_agg_arm_refused_by("sift_preagg", AGG_REFUSE_COST, RelationGetRelationName(index));
	}
	else
		sift_agg_arm_refused_by_shape("sift_preagg", AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index));
	return cost;
}
