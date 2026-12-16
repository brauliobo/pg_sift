#include "postgres.h"

#include "access/skey.h"
#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"

#ifdef SIFT_TESTING
#include "fmgr.h"
#endif

#include "agg/cost/derived_preagg.h"
#include "agg/cost/model.h"
#include "agg/qual/qual.h"
#include "agg/refuse.h"
#include "col/am/preds.h"
#include "col/api/rel.h"
#include "col/f2/agg/map_preagg_contract.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/family_meta.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/scan/int.h"
#include "col/f2/store/scan.h"
#include "core/horizon.h"
#include "core/quarantine/quarantine.h"
#include "core/subxact.h"

static bool
dummy_param_datum(Oid typ, Datum *out)
{
	switch (typ)
	{
		case BOOLOID:
			*out = BoolGetDatum(false);
			return true;
		case INT2OID:
			*out = Int16GetDatum(0);
			return true;
		case INT4OID:
			*out = Int32GetDatum(0);
			return true;
		case INT8OID:
			*out = Int64GetDatum(0);
			return true;
		case DATEOID:
			*out = DateADTGetDatum(0);
			return true;
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			*out = Int64GetDatum(0);
			return true;
		case FLOAT4OID:
			*out = Float4GetDatum(0.0f);
			return true;
		case FLOAT8OID:
			*out = Float8GetDatum(0.0);
			return true;
		case TEXTOID:
		case VARCHAROID:
			*out = PointerGetDatum(cstring_to_text_with_len("a", 1));
			return true;
		case BYTEAOID:
			*out = PointerGetDatum(cstring_to_text_with_len("", 0));
			return true;
		case UUIDOID:
			*out = PointerGetDatum(palloc0(16));
			return true;
		case NUMERICOID:
			*out = DirectFunctionCall1(int4_numeric, Int32GetDatum(0));
			return true;
		default:
			return false;
	}
}

static const Node *
strip_relabel(const Node *node)
{
	while (node != NULL && IsA(node, RelabelType))
		node = (const Node *) ((const RelabelType *) node)->arg;
	return node;
}

static Expr *
dummy_param_expr(const Node *rhs, bool is_array)
{
	const Node *inner = strip_relabel(rhs);
	const Param *p = IsA(inner, Param) ? (const Param *) inner : NULL;
	Const	   *cst;

	if (p == NULL || (p->paramkind != PARAM_EXTERN && p->paramkind != PARAM_EXEC))
		return NULL;
	if (is_array)
	{
		Oid			elemtype = get_element_type(p->paramtype);
		Datum		elem;
		int16		elmlen;
		bool		elmbyval;
		char		elmalign;
		ArrayType  *arr;

		if (!OidIsValid(elemtype) || !dummy_param_datum(elemtype, &elem))
			return NULL;
		get_typlenbyvalalign(elemtype, &elmlen, &elmbyval, &elmalign);
		arr = construct_array(&elem, 1, elemtype, elmlen, elmbyval, elmalign);
		cst = makeConst(p->paramtype, -1, p->paramcollid, -1, PointerGetDatum(arr), false, false);
	}
	else
	{
		Datum		val;
		int16		len;
		bool		byval;

		if (!dummy_param_datum(p->paramtype, &val))
			return NULL;
		get_typlenbyval(p->paramtype, &len, &byval);
		cst = makeConst(p->paramtype, p->paramtypmod, p->paramcollid, len, val, false, byval);
	}
	if (IsA(rhs, RelabelType))
	{
		const RelabelType *rt = (const RelabelType *) rhs;

		return (Expr *) makeRelabelType((Expr *) cst, rt->resulttype, rt->resulttypmod,
										rt->resultcollid, rt->relabelformat);
	}
	return (Expr *) cst;
}

static bool
plan_scan_quals(const List *quals, List **bound_out, Bitmapset **param_atts_out)
{
	List	   *bound = NIL;
	Bitmapset  *param_atts = NULL;
	bool		has_param = false;

	foreach_ptr(Node, qual, quals)
	{
		const List *args;
		const Node *rhs;

		if (IsA(qual, NullTest))
			continue;
		if (IsA(qual, OpExpr))
			args = castNode(OpExpr, qual)->args;
		else if (IsA(qual, ScalarArrayOpExpr))
			args = castNode(ScalarArrayOpExpr, qual)->args;
		else
			return false;
		rhs = lsecond(args);
		if (IsA(rhs, Const))
			continue;
		if (IsA(strip_relabel(rhs), Param))
		{
			has_param = true;
			continue;
		}
		return false;
	}
	if (!has_param)
	{
		*bound_out = (List *) quals;
		*param_atts_out = NULL;
		return true;
	}
	foreach_ptr(Node, qual, quals)
	{
		const bool	is_saop = IsA(qual, ScalarArrayOpExpr);
		const List *orig_args = IsA(qual, OpExpr) ? castNode(OpExpr, qual)->args :
			is_saop ? castNode(ScalarArrayOpExpr, qual)->args : NIL;

		if (orig_args != NIL && !IsA(lsecond(orig_args), Const))
		{
			Node	   *copy = copyObject(qual);
			List	   *cargs = is_saop ? castNode(ScalarArrayOpExpr, copy)->args : castNode(OpExpr, copy)->args;
			Expr	   *dummy = dummy_param_expr(lsecond(cargs), is_saop);
			const Node *lhs = strip_relabel(linitial(cargs));

			if (dummy == NULL)
				return false;
			lsecond(cargs) = dummy;
			if (IsA(lhs, Var) && ((const Var *) lhs)->varattno > 0)
				param_atts = bms_add_member(param_atts, ((const Var *) lhs)->varattno);
			bound = lappend(bound, copy);
		}
		else
			bound = lappend(bound, qual);
	}
	*bound_out = bound;
	*param_atts_out = param_atts;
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
bindable_quals(Relation heap, Relation index, Relation base, const SiftF2Store *store, const SiftAggSpec *spec,
			   const SiftPreaggIndexSpec *definition, const SiftPreaggCubeStats *cube_stats,
			   const SiftPreaggFamilyMeta *family_meta,
			   bool *hybrid_used, int *matched_cube, double *residual_frac)
{
	SiftStoreQuals quals = {.possible = true};
	SiftColPred *preds = NULL;
	int			npreds = 0;
	Bitmapset  *param_atts = NULL;
	const SiftAggSpec *match_spec = spec;
	SiftAggSpec opt_spec;
	List	   *opt_iq = NIL,
			   *opt_vq = NIL;
	int			opt_prune_n = 0;

	if (!spec->is_table && !spec->derived_quals_implied &&
		sift_agg_qual_plan_optional(spec, base, &opt_iq, &opt_vq, &opt_prune_n))
	{
		opt_spec = *spec;
		opt_spec.indexqual = opt_iq;
		opt_spec.vqual = opt_vq;
		opt_spec.vqual_prune_n = opt_prune_n;
		spec = &opt_spec;
		match_spec = spec;
	}

	if (!spec->derived_quals_implied && (spec->indexqual != NIL || spec->jsonqual != NIL))
	{
		List	   *plan_quals = NIL;

		if (!plan_scan_quals(spec->indexqual, &plan_quals, &param_atts))
			return false;
		if (spec->is_table)
			sift_f2_store_compile_quals(base, store, plan_quals, spec->jsonqual, CurrentMemoryContext, &quals);
		else
		{
			ScanKey keys;
			int nkeys, nrt;
			IndexRuntimeKeyInfo *runtime;

			sift_agg_qual_scankeys(NULL, spec->jsonqual, base, plan_quals, 0, &keys, &nkeys, &runtime, &nrt);
			quals = sift_agg_preagg_scan_preds(base, keys, nkeys);
		}
	}
	if (!quals.possible || quals.recheck)
		return false;
	preds = quals.preds;
	npreds = quals.npreds;
	if (!spec->derived_quals_implied && RelationGetIndexPredicate(index) != NIL)
	{
		SiftPreaggStored tmp = {.index = index};

		if (spec->vqual != NIL)
			match_spec = sift_preagg_stored_residual(&tmp, spec);
		if (npreds > 0)
		{
			Bitmapset  *implied = sift_preagg_stored_implied_preds(&tmp, base, store->schema, preds, npreds);

			if (implied != NULL)
			{
				SiftColPred *kept = palloc_array(SiftColPred, npreds);
				int			nkept = 0;

				for (int k = 0; k < npreds; k++)
				{
					const AttrNumber att = store->schema->cols[preds[k].col].attno;

					if (!bms_is_member(k, implied) || (att > 0 && bms_is_member(att, param_atts)))
						kept[nkept++] = preds[k];
				}
				preds = kept;
				npreds = nkept;
				bms_free(implied);
			}
		}
	}
	return sift_agg_preagg_matches(match_spec, heap, base, store, definition, cube_stats, family_meta, preds, npreds,
								   definition->granularity == SIFT_PREAGG_GRANULE, hybrid_used, matched_cube, residual_frac);
}

typedef struct PreaggCubeStatsCache
{
	int			ncubes;
	uint64		cube_bytes[SIFT_PREAGG_MAX_CUBES];
	double		cube_cells[SIFT_PREAGG_MAX_CUBES];
	uint64		total_cube_bytes;
	uint64		sample_part_bytes;
	bool		valid;
} PreaggCubeStatsCache;

typedef struct PreaggCostMemo
{
	Oid index;
	Oid base;
	uint64 inval;
	CommandId cid;
	uint64 linked_rows;
	uint64 base_rows;
	uint64 manifest_lag;
	uint64 bytes;
	bool ready;
	PreaggCubeStatsCache cube_stats;
	const SiftPreaggIndexSpec *definition;
	bool has_family_meta;
	SiftPreaggFamilyMeta family_meta;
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
	PreaggCubeStatsCache cube_stats;
	bool		valid;
} DerivedHdrCacheEntry;

static double
sample_soa_cube_cells(Relation index, const SiftPreaggPart *pp, int k, double fallback)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[k];
	const SiftSecDirEntry *sec = sift_part_section(pp->part, pp->sec_tag);
	const uint32 ng = pp->hdr.ngranules;
	const uint32 nsample = Min(ng, 4u);
	uint64		total_cells = 0;
	uint32		sampled = 0;

	if (sec == NULL || pp->wire_layout != SIFT_PAG_WIRE_SOA || ng == 0)
		return fallback;
	for (uint32 i = 0; i < nsample; i++)
	{
		const uint32 g = nsample == 1 ? 0 : (uint32) (((uint64) i * (ng - 1)) / (nsample - 1));
		uint32		span[2] = {0, 0};
		uint64		wlen;
		uint8		hdr[16];
		uint32		nc = 0;

		if ((uint64) cd->gran_dir_off + ((uint64) g + 2) * sizeof(uint32) > pp->sec_len)
			break;
		sift_part_read_section_bytes(index, pp->part, sec,
									 pp->sec_base + cd->gran_dir_off + (uint64) g * sizeof(uint32),
									 sizeof(span), span);
		if (span[1] < span[0])
			continue;
		wlen = (uint64) (span[1] - span[0]);
		if (wlen == 0)
		{
			sampled++;
			continue;
		}
		if ((uint64) cd->cells_off + (uint64) span[1] > pp->sec_len)
			continue;
		sift_part_read_section_bytes(index, pp->part, sec,
									 pp->sec_base + cd->cells_off + (uint64) span[0],
									 Min(wlen, (uint64) sizeof(hdr)), hdr);
		if (sift_preagg_soa_gran_inspect(cd, hdr, Min(wlen, (uint64) sizeof(hdr)), NULL, &nc, NULL, NULL))
		{
			total_cells += nc;
			sampled++;
		}
	}
	return sampled > 0 ? ((double) total_cells / (double) sampled) * (double) ng : fallback;
}

static void
sample_cube_stats(Relation index, const SiftColMetaPageData *meta, const SiftDerivedLinkHeader *header,
				  PreaggCubeStatsCache *out)
{
	MemoryContext scratch;
	MemoryContext old;
	SiftDerivedLedger ledger = {0};
	SiftDerivedRecord sample = {0};
	bool		have_sample = false;

	memset(out, 0, sizeof(*out));
	if (header->derived_state != SIFT_DERIVED_READY || header->total_linked_rows == 0 || meta->nderived_links == 0)
		return;
	scratch = AllocSetContextCreate(CurrentMemoryContext, "sift preagg cost sample", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(scratch);
	if (sift_derived_meta_has_dir(meta))
	{
		sift_derived_dir_read(index, meta, &ledger, true, &sample);
		have_sample = sample.link.derived_gen != 0;
	}
	else
	{
		const SiftDerivedRecord *rec;

		sift_derived_ledger_read(index, meta, &ledger, false);
		rec = sift_derived_record(&ledger, SIFT_DERIVED_GLOBAL_GEN);
		if (rec != NULL && rec->link.derived_gen != 0)
		{
			sample = *rec;
			have_sample = true;
		}
		else
		{
			for (int i = 0; i < ledger.n; i++)
			{
				SiftDerivedRecord item;
				const SiftDerivedRecord *r = sift_derived_get(&ledger, i, &item);

				if (r->link.derived_gen != 0)
				{
					sample = *r;
					have_sample = true;
					break;
				}
			}
		}
	}
	if (have_sample)
	{
		const SiftPart *part = sift_part_open_desc(index, &sample.part, sift_derived_part_id(index));
		const SiftPreaggPart *pp = part != NULL ? sift_preagg_part_open(index, part) : NULL;

		if (pp != NULL && pp->hdr.ncubes > 0 && pp->hdr.ncubes <= SIFT_PREAGG_MAX_CUBES)
		{
			out->ncubes = pp->hdr.ncubes;
			for (int k = 0; k < pp->hdr.ncubes; k++)
			{
				const SiftPreaggCubeStats st = sift_preagg_part_cube_stats(pp, k);

				out->cube_bytes[k] = st.bytes;
				out->cube_cells[k] = sample_soa_cube_cells(index, pp, k, st.est_cells);
				out->total_cube_bytes += st.bytes;
			}
			out->sample_part_bytes = sample.part.nbytes;
			out->valid = true;
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
}

static bool
cached_derived_header(Relation index, const SiftColMetaPageData *meta,
					  SiftDerivedLinkHeader *out, PreaggCubeStatsCache *stats_out)
{
	static DerivedHdrCacheEntry ring[DERIVED_HDR_CACHE_SIZE];
	static int	next_slot;
	SiftDerivedLedger ledger;
	PreaggCubeStatsCache stats = {0};

	for (int i = 0; i < DERIVED_HDR_CACHE_SIZE; i++)
		if (ring[i].valid && ring[i].link_blk == meta->derived_link_blk &&
			ring[i].nlinks == meta->nderived_links && ring[i].link_gen == meta->derived_link_gen &&
			RelFileLocatorEquals(ring[i].locator, index->rd_locator))
		{
			*out = ring[i].header;
			*stats_out = ring[i].cube_stats;
			return true;
		}
	sift_derived_ledger_read(index, meta, &ledger, true);
	sample_cube_stats(index, meta, &ledger.header, &stats);
	*out = ledger.header;
	*stats_out = stats;
	for (int i = 0; i < DERIVED_HDR_CACHE_SIZE; i++)
		if (ring[i].valid && RelFileLocatorEquals(ring[i].locator, index->rd_locator))
		{
			ring[i].link_blk = meta->derived_link_blk;
			ring[i].nlinks = meta->nderived_links;
			ring[i].link_gen = meta->derived_link_gen;
			ring[i].header = ledger.header;
			ring[i].cube_stats = stats;
			return false;
		}
	ring[next_slot] = (DerivedHdrCacheEntry) {
		.locator = index->rd_locator,
		.link_blk = meta->derived_link_blk,
		.nlinks = meta->nderived_links,
		.link_gen = meta->derived_link_gen,
		.header = ledger.header,
		.cube_stats = stats,
		.valid = true
	};
	next_slot = (next_slot + 1) % DERIVED_HDR_CACHE_SIZE;
	return false;
}

typedef struct ReadCostFactsCtx
{
	PreaggCostMemo *facts;
	Relation	heap;
	Relation	index;
	Relation	base;
} ReadCostFactsCtx;

static void
read_cost_facts_cb(void *arg)
{
	ReadCostFactsCtx *ctx = arg;
	PreaggCostMemo *facts = ctx->facts;
	Relation	heap = ctx->heap;
	Relation	index = ctx->index;
	Relation	base = ctx->base;
	const bool guarded = sift_horizon_read_guard(index);
	const SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLinkHeader header;
	PreaggCubeStatsCache stats = {0};

#ifdef SIFT_TESTING
	header_reads++;
#endif
	cached_derived_header(index, &meta, &header, &stats);
	sift_horizon_read_unguard(index, guarded);
	const SiftDerivedBase binding = sift_derived_bound(heap, index, base);
	const SiftDerivedLinkHeader identity = sift_derived_identity(&binding, index);

	facts->ready = binding.rel != NULL && header.derived_state == SIFT_DERIVED_READY &&
		header.total_linked_rows != 0 && sift_derived_same_base(&header, &identity);
	facts->definition = NULL;
	facts->base_rows = 0;
	facts->manifest_lag = 0;
	facts->cube_stats = stats;
	if (facts->ready)
	{
		const SiftColMetaPageData base_meta = sift_col_meta_read(base);
		uint64 global_derived_bytes = 0;

		for (int i = 0; i < lengthof(header.global_derived_bytes); i++)
			global_derived_bytes |= (uint64) header.global_derived_bytes[i] << (8 * i);

		facts->linked_rows = header.total_linked_rows;
		facts->base_rows = base_meta.total_rows;
		facts->manifest_lag = base_meta.manifest_version > header.synced_base_manifest_version
			? base_meta.manifest_version - header.synced_base_manifest_version : 0;
		facts->bytes = global_derived_bytes > 0 ? global_derived_bytes : header.total_derived_bytes;
		facts->definition = sift_preagg_index_prepare(heap, index, &binding, false);
		facts->has_family_meta = false;
		memset(&facts->family_meta, 0, sizeof(facts->family_meta));
		if (facts->definition != NULL && (meta.common.compat_flags & SIFT_F24_CUBE_FAMILY_META) != 0 &&
			(facts->definition->plan.ncubes > 1 || facts->definition->ncond_streams > 0))
		{
			const bool	is_global = facts->definition->granularity == SIFT_PREAGG_GLOBAL;
			SiftDerivedLedger full_ledger;
			uint32		total_parts = 0;
			uint32		sampled = 0;

			sift_derived_ledger_read(index, &meta, &full_ledger, false);
			for (uint32 i = 0; full_ledger.records != NULL && i < meta.nderived_links; i++)
			{
				const SiftDerivedRecord *rec = &full_ledger.records[i];
				SiftPart   *dpart;
				SiftPreaggFamilyMeta pm;

				if (rec->link.derived_gen == 0 || rec->part.header_blk == InvalidBlockNumber)
					continue;
				if (is_global && rec->link.src_gen != SIFT_DERIVED_GLOBAL_GEN)
					continue;
				total_parts++;
				if (!is_global && sampled >= 4)
					continue;
				dpart = sift_part_open_desc(index, &rec->part, sift_derived_part_id(index));
				if (dpart != NULL && sift_preagg_family_meta_read(index, dpart, &pm))
				{
					sift_preagg_family_meta_accum(&facts->family_meta, &pm);
					facts->has_family_meta = true;
					sampled++;
				}
			}
			if (facts->has_family_meta && !is_global && sampled > 0 && total_parts > sampled)
			{
				const double scale = (double) total_parts / (double) sampled;

				facts->family_meta.hdr.total_stream_bytes = (uint64) ((double) facts->family_meta.hdr.total_stream_bytes * scale);
				for (uint16 k = 0; k < facts->family_meta.hdr.ncubes; k++)
				{
					facts->family_meta.cube[k].cell_count = (uint64) ((double) facts->family_meta.cube[k].cell_count * scale);
					facts->family_meta.cube[k].stream_bytes = (uint64) ((double) facts->family_meta.cube[k].stream_bytes * scale);
					facts->family_meta.cube[k].block_count = (uint32) ((double) facts->family_meta.cube[k].block_count * scale);
				}
			}
		}
	}
	else
		sift_derived_note_unusable(index, &binding, &header, "sift_preagg");
}

static void
read_cost_facts(PreaggCostMemo *facts, Relation heap, Relation index, Relation base)
{
	ReadCostFactsCtx ctx = {.facts = facts, .heap = heap, .index = index, .base = base};

	facts->ready = false;
	facts->definition = NULL;
	facts->base_rows = 0;
	facts->manifest_lag = 0;
	facts->has_family_meta = false;
	memset(&facts->cube_stats, 0, sizeof(facts->cube_stats));
	if (!sift_derived_quarantine_guard(index, read_cost_facts_cb, &ctx, CurrentMemoryContext,
									   "could not be inspected during planning"))
	{
		facts->ready = false;
		facts->definition = NULL;
		facts->base_rows = 0;
		facts->manifest_lag = 0;
		facts->has_family_meta = false;
		memset(&facts->cube_stats, 0, sizeof(facts->cube_stats));
	}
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

bool
sift_agg_derived_preagg_lookup_cost(Relation heap, Relation index, Relation base, double rows, double *cost_out)
{
	PreaggCostMemo local = {0};
	const PreaggCostMemo *facts = cost_facts(heap, index, base, &local);
	const SiftPreaggIndexSpec *definition = facts->definition;
	double		covered, uncovered, stale_boundary, est_bytes, est_cells;
	uint32		cell_size = sizeof(SiftPreaggGroupHdr);
	uint8		ndims = 0;

	if (!facts->ready || definition == NULL)
		return false;
	covered = Min(rows, (double) facts->linked_rows);
	uncovered = Max(Max(0.0, rows - covered),
					facts->base_rows > facts->linked_rows ? (double) (facts->base_rows - facts->linked_rows) : 0.0);
	stale_boundary = facts->manifest_lag > 0
		? Min(covered * 0.25, (double) sift_f2_granule_rows() * (double) Min(facts->manifest_lag, (uint64) 64)) : 0.0;
	est_bytes = (double) facts->bytes;
	if (definition->plan.ncubes > 0)
	{
		cell_size = (uint32) sift_pag_cell_size(&definition->plan.cube[0]);
		ndims = definition->plan.cube[0].ndims;
	}
	est_cells = est_bytes / Max((double) cell_size, 1.0);
	if (facts->cube_stats.valid && facts->cube_stats.total_cube_bytes > 0)
	{
		double		total_cells = 0.0;

		for (int k = 0; k < facts->cube_stats.ncubes; k++)
			total_cells += facts->cube_stats.cube_cells[k];
		est_cells = total_cells * (est_bytes / (double) facts->cube_stats.total_cube_bytes);
	}
	*cost_out = sift_preagg_physical_cost(&(SiftPreaggCostInput) {
		.cube_bytes = est_bytes,
		.est_cells = est_cells,
		.uncovered_rows = uncovered,
		.boundary_rows = stale_boundary,
		.cell_size = cell_size,
		.ndims = ndims
	});
	return true;
}

static void
scale_cube_stats(const PreaggCostMemo *facts, const SiftPreaggIndexSpec *definition, double selectivity, bool can_prune,
				 SiftPreaggCubeStats *out)
{
	const double sel = can_prune ? selectivity : 1.0;
	const int	ncubes = definition->plan.ncubes;
	const bool	have = facts->cube_stats.valid && facts->cube_stats.ncubes == ncubes &&
		facts->cube_stats.total_cube_bytes > 0;

	for (int k = 0; k < ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &definition->plan.cube[k];
		const uint32 cell = (uint32) sift_pag_cell_size(cd);
		double		bytes;
		double		cells;

		if (have)
		{
			const double part_scale = facts->cube_stats.sample_part_bytes > 0
				? Max((double) facts->bytes / (double) facts->cube_stats.sample_part_bytes, 1.0)
				: (double) facts->bytes / (double) facts->cube_stats.total_cube_bytes;

			bytes = (double) facts->cube_stats.cube_bytes[k] * part_scale * sel;
			cells = facts->cube_stats.cube_cells[k] * part_scale * sel;
		}
		else
		{
			bytes = ((double) facts->bytes / (double) Max(ncubes, 1)) * sel;
			cells = bytes / Max((double) cell, 1.0);
		}
		out[k] = (SiftPreaggCubeStats) {
			.bytes = (uint64) Max(bytes, 0.0),
			.est_cells = cells,
			.cell_size = cell,
			.ndims = cd->ndims
		};
	}
}

/*
 * Row-scan equivalent work of answering from a stored cube: fixed derived open
 * overhead plus per-cell decode/fold/distinct/remap work and I/O.
 */
static double
stored_equiv_rows(const SiftAggSpec *spec, const SiftPreaggCubeDesc *cube,
				  double cells, double bytes, double uncovered, double boundary)
{
	double		per_cell = 0.75 + 0.10 * Max((double) cube->ndims, 1.0);
	const double fixed_startup = 16.0;
	const double io_equiv = bytes / (double) BLCKSZ;

	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].kind == SAGG_COUNT_DISTINCT || spec->agg[j].kind == SAGG_SUM_DISTINCT)
			per_cell += 0.10;
	for (int d = 0; d < cube->ndims; d++)
		if (cube->dim_kind[d] == SIFT_PDIM_DICT32 || cube->dim_kind[d] == SIFT_PDIM_IMAGE32)
			per_cell += 0.05;
	return uncovered + boundary + fixed_startup + Max(cells, 1.0) * per_cell + io_equiv;
}

static void
price_matched_cube(Relation index, const PreaggCostMemo *facts, const SiftPreaggIndexSpec *definition,
				   const SiftPreaggCubeStats *scaled, const SiftAggSpec *spec, double groups, double rows,
				   double selectivity, bool can_prune, bool hybrid_used, int matched_cube, double residual_frac,
				   SiftRefusalCandidate *cand, SiftDerivedPreaggCost *cost)
{
	const SiftPreaggCubeDesc *cube = &definition->plan.cube[matched_cube];
	const SiftPreaggCubeStats *st = &scaled[matched_cube];
	const double covered = Min(rows, (double) facts->linked_rows);
	const double base_uncovered = facts->base_rows > facts->linked_rows
		? (double) (facts->base_rows - facts->linked_rows) * selectivity : 0.0;
	const double residual_rows = residual_frac > 0.0 ? covered * residual_frac : 0.0;
	const double stored_scale = Max(1.0 - residual_frac, 0.0);
	const double uncovered = Max(Max(0.0, rows - covered), base_uncovered) + residual_rows;
	const double stale_boundary = facts->manifest_lag > 0
		? Min(covered * 0.25, (double) sift_f2_granule_rows() * (double) Min(facts->manifest_lag, (uint64) 64)) : 0.0;
	const double hybrid_boundary = hybrid_used ? Min(covered * 0.25, (double) sift_f2_granule_rows()) : 0.0;
	const double boundary = hybrid_boundary + stale_boundary;
	const double est_bytes = (double) st->bytes * stored_scale;
	const double est_cells = st->est_cells * stored_scale;

	cand->cube_ordinal = matched_cube;
	cand->coverage = rows > 0.0 ? covered / rows : 0.0;
	cost->cube_ordinal = matched_cube;
	cost->coverage = cand->coverage;
	if (IsolationIsSerializable() && definition->granularity != SIFT_PREAGG_GRANULE)
	{
		sift_agg_arm_candidate_refused("sift_preagg", cand, AGG_REFUSE_SERIALIZABLE, RelationGetRelationName(index), false);
		return;
	}
	if (facts->has_family_meta && matched_cube < facts->family_meta.hdr.ncubes)
	{
		const SiftPreaggCubeMeta *cm = &facts->family_meta.cube[matched_cube];
		const SiftPreaggRouteInput rin = {
			.selectivity = selectivity,
			.groups = groups,
			.uncovered_rows = uncovered + boundary,
			.granule_grain = definition->granularity == SIFT_PREAGG_GRANULE,
			.has_scope = spec->scope_weights != NULL,
			.has_lookup = spec->ext != NULL,
			.uncovered_preds = 0
		};
		const double fm_bytes = (double) cm->stream_bytes * (can_prune ? selectivity : 1.0) * stored_scale;
		const double fm_cells = Max((double) cm->cell_count * (can_prune ? selectivity : 1.0) * stored_scale, est_cells);

		cost->rows = stored_equiv_rows(spec, cube, fm_cells > 0.0 ? fm_cells : groups, fm_bytes,
									   uncovered, definition->granularity == SIFT_PREAGG_GLOBAL ? stale_boundary : boundary);
		cost->rank = sift_preagg_cube_route_cost(cm, &rin);
	}
	else
	{
		cost->rows = stored_equiv_rows(spec, cube, est_cells > 0.0 ? est_cells : groups, est_bytes,
									   uncovered, definition->granularity == SIFT_PREAGG_GLOBAL ? stale_boundary : boundary);
		cost->rank = sift_preagg_physical_cost(&(SiftPreaggCostInput) {
			.cube_bytes = est_bytes,
			.est_cells = est_cells,
			.uncovered_rows = uncovered,
			.boundary_rows = boundary,
			.cell_size = st->cell_size,
			.ndims = cube->ndims
		});
	}
	cost->cube = matched_cube;
	if (cost->rows >= rows)
		sift_agg_arm_candidate_refused("sift_preagg", cand, AGG_REFUSE_COST, RelationGetRelationName(index), false);
}

SiftDerivedPreaggCost
sift_agg_derived_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows, double selectivity)
{
	PreaggCostMemo local = {0};
	const PreaggCostMemo *facts = cost_facts(heap, index, base, &local);
	const SiftPreaggIndexSpec *definition = facts->definition;
	SiftDerivedPreaggCost cost = {.rows = rows, .cube = -1, .cube_ordinal = -1, .coverage = -1.0};
	SiftPreaggCubeStats scaled[SIFT_PREAGG_MAX_CUBES];
	SiftRefusalCandidate cand = {.indexoid = RelationGetRelid(index), .amoid = index->rd_rel->relam, .cube_ordinal = -1, .coverage = -1.0};
	bool		hybrid_used = false;
	int			matched_cube = 0;
	double		residual_frac = 0.0;

	const bool	can_prune = definition != NULL &&
		(definition->granularity == SIFT_PREAGG_GRANULE ||
		 (sift_col_meta_read(index).common.compat_flags & SIFT_F24_SOA_PAG2) != 0);

	if (!facts->ready || definition == NULL)
		return cost;
	if (spec->ext != NULL && definition->granularity != SIFT_PREAGG_GRANULE)
	{
		sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index), true);
		return cost;
	}
	scale_cube_stats(facts, definition, selectivity, can_prune, scaled);
	if (bindable_quals(heap, index, base, sift_f2_store_open(base), spec, definition, scaled,
					   facts->has_family_meta ? &facts->family_meta : NULL,
					   &hybrid_used, &matched_cube, &residual_frac))
		price_matched_cube(index, facts, definition, scaled, spec, groups, rows, selectivity,
						   can_prune, hybrid_used, matched_cube, residual_frac, &cand, &cost);
	else
		sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index), true);
	return cost;
}

static bool
map_qual_constrains_leaf(const SiftAggSpec *spec, const int *first, int natt, int target_leaf)
{
	if (target_leaf < 0 || first == NULL || spec == NULL || spec->ext == NULL)
		return false;
	for (int d = 0; d < spec->ext->ndims; d++)
	{
		const SiftAggXDim *xd = &spec->ext->dim[d];

		if (xd->mode == SAGG_J_RANGE_SMALL && xd->nkeys > 0 && xd->fsrc[0] == SAGG_SRC_ATTR &&
			xd->fatt[0] > 0 && xd->fatt[0] <= natt && first[xd->fatt[0]] == target_leaf)
			return true;
	}
	for (int pass = 0; pass < 2; pass++)
	{
		const List *quals = pass == 0 ? spec->ext->where : spec->vqual;

		foreach_ptr(Node, q, quals)
		{
			const Node *a = NULL,
					   *b = NULL;
			const Var  *v = NULL;

			if (IsA(q, OpExpr) && list_length(((const OpExpr *) q)->args) == 2)
			{
				a = strip_relabel((const Node *) linitial(((const OpExpr *) q)->args));
				b = strip_relabel((const Node *) lsecond(((const OpExpr *) q)->args));
			}
			else if (IsA(q, ScalarArrayOpExpr) && list_length(((const ScalarArrayOpExpr *) q)->args) == 2)
				a = strip_relabel((const Node *) linitial(((const ScalarArrayOpExpr *) q)->args));
			v = (a != NULL && IsA(a, Var)) ? (const Var *) a : (b != NULL && IsA(b, Var)) ? (const Var *) b : NULL;
			if (v != NULL && v->varattno > 0 && v->varattno <= natt && first[v->varattno] == target_leaf)
				return true;
		}
	}
	return false;
}

static bool
map_has_lookup_dim(const SiftAggSpec *spec)
{
	if (spec == NULL || spec->ext == NULL)
		return false;
	for (int d = 0; d < spec->ext->ndims; d++)
	{
		const SiftAggXDim *xd = &spec->ext->dim[d];

		if ((xd->mode == SAGG_J_INNER_EQUI || xd->mode == SAGG_J_SEMI_EQUI) && xd->nkeys > 0 && xd->fsrc[0] == SAGG_SRC_ATTR)
			return true;
	}
	return false;
}

SiftDerivedPreaggCost
sift_agg_derived_map_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec,
								 double groups, double rows, double selectivity)
{
	PreaggCostMemo local = {0};
	const PreaggCostMemo *facts = cost_facts(heap, index, base, &local);
	const SiftPreaggIndexSpec *definition = facts->definition;
	SiftDerivedPreaggCost cost = {.rows = rows, .cube = -1, .cube_ordinal = -1, .coverage = -1.0};
	SiftPreaggCubeStats scaled[SIFT_PREAGG_MAX_CUBES];
	SiftRefusalCandidate cand = {.indexoid = RelationGetRelid(index), .amoid = index->rd_rel->relam, .cube_ordinal = -1, .coverage = -1.0};
	int			matched_cube = -1;
	const bool	layout_prunable = definition != NULL &&
		(definition->granularity == SIFT_PREAGG_GRANULE || (sift_col_meta_read(index).common.compat_flags & SIFT_F24_SOA_PAG2) != 0);

	if (!facts->ready || definition == NULL)
		return cost;
	scale_cube_stats(facts, definition, selectivity, layout_prunable, scaled);
	if (sift_agg_map_preagg_plan_match(spec, base, definition, scaled, &matched_cube))
	{
		const SiftPreaggCubeDesc *cube = &definition->plan.cube[matched_cube];
		const int  *first = spec->is_table ? sift_f2_store_open(base)->att_first : sift_col_rel(base)->first;
		const int	natt = RelationGetNumberOfAttributes(base);
		const int	base_lead = !spec->is_table && sift_f2_rel(base)->nkey > 0 ? (int) sift_f2_rel(base)->key_cols[0] : -1;
		const int	cube_lead = cube->ndims > 0 ? (int) cube->dim_leaf[0] : -1;
		const bool	can_prune = layout_prunable &&
			(map_qual_constrains_leaf(spec, first, natt, base_lead) || map_qual_constrains_leaf(spec, first, natt, cube_lead));

		if (!can_prune)
			scale_cube_stats(facts, definition, selectivity, false, scaled);
		if (map_has_lookup_dim(spec))
		{
			const double kept_cells = facts->has_family_meta && matched_cube < facts->family_meta.hdr.ncubes
				? (double) facts->family_meta.cube[matched_cube].cell_count * (can_prune ? selectivity : 1.0)
				: (double) scaled[matched_cube].est_cells;
			const double match_frac = selectivity * ((spec->key_share > 0.0 && spec->key_share < 1.0) ? spec->key_share : 1.0);
			bool		has_dist = false;

			for (int j = 0; j < spec->naggs; j++)
				has_dist |= spec->agg[j].kind == SAGG_COUNT_DISTINCT;
			if (kept_cells >= 64.0 &&
				kept_cells * sift_preagg_elem_cube_per_cell(cube, has_dist) >=
				sift_preagg_elem_raw_budget((uint64) Max(rows, 1.0), match_frac, has_dist, false))
			{
				cost.cube_ordinal = cand.cube_ordinal = matched_cube;
				cost.coverage = cand.coverage = rows > 0.0 ? Min(rows, (double) facts->linked_rows) / rows : 0.0;
				cost.cube = matched_cube;
				sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_COST, RelationGetRelationName(index), false);
				return cost;
			}
		}
		price_matched_cube(index, facts, definition, scaled, spec, groups, rows, selectivity, can_prune, false, matched_cube, 0.0, &cand, &cost);
	}
	else
		sift_agg_arm_candidate_refused("sift_preagg", &cand, AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index), true);
	return cost;
}
