#include "postgres.h"

#include "access/skey.h"
#include "access/xact.h"
#include "catalog/pg_statistic.h"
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
#include "utils/syscache.h"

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
#include "col/f2/agg/preagg_cost_hdr.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/family_meta.h"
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

typedef struct PreaggCostMemo
{
	Oid index;
	Oid base;
	uint64 inval;
	CommandId cid;
	bool facts_loaded;
	bool soa_pag2;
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

typedef struct ReadCostFactsCtx
{
	PreaggCostMemo *facts;
	const SiftPreaggIndexSpec *cached_def;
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
	SiftPreaggCostSynopsis syn;
	bool		has_syn = false;
	const SiftColMetaPageData meta = sift_preagg_cost_synopsis_read_meta(index, &syn, &has_syn);
	SiftDerivedLinkHeader header;
	PreaggCubeStatsCache stats = {0};

#ifdef SIFT_TESTING
	header_reads++;
#endif
	sift_agg_preagg_cached_header(index, &meta, has_syn ? &syn : NULL, &header, &stats);
	sift_horizon_read_unguard(index, guarded);
	const SiftDerivedBase binding = sift_derived_bound(heap, index, base);
	const SiftDerivedLinkHeader identity = sift_derived_identity(&binding, index);

	facts->ready = binding.rel != NULL && header.derived_state == SIFT_DERIVED_READY &&
		header.total_linked_rows != 0 && sift_derived_same_base(&header, &identity);
	facts->soa_pag2 = (meta.common.compat_flags & SIFT_F24_SOA_PAG2) != 0;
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
		facts->definition = ctx->cached_def != NULL ? ctx->cached_def : sift_preagg_index_prepare(heap, index, &binding, false);
		facts->has_family_meta = false;
		memset(&facts->family_meta, 0, sizeof(facts->family_meta));
		if (facts->definition != NULL && (meta.common.compat_flags & SIFT_F24_CUBE_FAMILY_META) != 0 &&
			(facts->definition->plan.ncubes > 1 || facts->definition->ncond_streams > 0))
			facts->has_family_meta = sift_agg_preagg_cached_family_meta(
				index, &meta, facts->definition->granularity == SIFT_PREAGG_GLOBAL, &facts->family_meta);
	}
	else
		sift_derived_note_unusable(index, &binding, &header, "sift_preagg");
}

static void
read_cost_facts(PreaggCostMemo *facts, Relation heap, Relation index, Relation base)
{
	ReadCostFactsCtx ctx = {.facts = facts, .cached_def = facts->definition, .heap = heap, .index = index, .base = base};

	facts->ready = false;
	facts->soa_pag2 = false;
	facts->definition = NULL;
	facts->base_rows = 0;
	facts->manifest_lag = 0;
	facts->has_family_meta = false;
	memset(&facts->cube_stats, 0, sizeof(facts->cube_stats));
	if (!sift_derived_quarantine_guard(index, read_cost_facts_cb, &ctx, CurrentMemoryContext,
									   "could not be inspected during planning"))
	{
		facts->ready = false;
		facts->soa_pag2 = false;
		facts->definition = NULL;
		facts->base_rows = 0;
		facts->manifest_lag = 0;
		facts->has_family_meta = false;
		memset(&facts->cube_stats, 0, sizeof(facts->cube_stats));
	}
}

static PreaggCostMemo *
memo_entry(Relation index, Relation base, PreaggCostMemo *local, MemoryContext *cx_out)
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
	else
		found = local->index == indexoid;
	if (!found || entry->base != baseoid || entry->inval != inval || entry->cid != cid)
	{
		*entry = (PreaggCostMemo) {
			.index = indexoid,
			.base = baseoid,
			.inval = inval,
			.cid = cid
		};
	}
	if (cx_out != NULL)
		*cx_out = cx;
	return entry;
}

static const SiftPreaggIndexSpec *
catalog_definition(Relation heap, Relation index, Relation base, SiftF2Store *store,
				   PreaggCostMemo *local, bool *covered_out)
{
	MemoryContext cx = NULL;
	PreaggCostMemo *entry = memo_entry(index, base, local, &cx);
	MemoryContext old;
	SiftDerivedBase binding;
	int			bit = -1;

	*covered_out = false;
	if (entry->definition != NULL)
	{
		*covered_out = true;
		return entry->definition;
	}
	if (entry->facts_loaded)
		return NULL;
	if (base != heap && (!base->rd_index->indisvalid || !base->rd_index->indisready || sift_col_rel(base)->stale))
		return NULL;
	old = MemoryContextSwitchTo(cx != NULL ? cx : CurrentMemoryContext);
	binding = sift_derived_base_of(heap, index, base, store);
	while ((bit = bms_next_member(binding.required, bit)) >= 0)
	{
		const int	att = bit + FirstLowInvalidHeapAttributeNumber;

		if (att <= 0 || binding.leaf[att] < 0)
		{
			MemoryContextSwitchTo(old);
			return NULL;
		}
	}
	entry->definition = sift_preagg_index_prepare(heap, index, &binding, false);
	MemoryContextSwitchTo(old);
	*covered_out = true;
	return entry->definition;
}

static const PreaggCostMemo *
cost_facts(Relation heap, Relation index, Relation base, PreaggCostMemo *local)
{
	MemoryContext cx = NULL;
	PreaggCostMemo *entry = memo_entry(index, base, local, &cx);

	if (!entry->facts_loaded)
	{
		MemoryContext old = MemoryContextSwitchTo(cx != NULL ? cx : CurrentMemoryContext);

		read_cost_facts(entry, heap, index, base);
		entry->facts_loaded = true;
		MemoryContextSwitchTo(old);
	}
	return entry;
}

/* the share of the rows of the base whose parts the derived index links: the executor reads the parts it does not link raw */
double
sift_agg_derived_preagg_share(Relation heap, Relation index, Relation base)
{
	PreaggCostMemo local = {0};
	const PreaggCostMemo *facts = cost_facts(heap, index, base, &local);

	if (!facts->ready || facts->base_rows == 0)
		return 0.0;
	return Min((double) facts->linked_rows / (double) facts->base_rows, 1.0);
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
sift_agg_derived_preagg_lookup_cost(Relation heap, Relation index, Relation base, double rows, double *cost_out, double *uncovered_share_out)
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
	if (uncovered_share_out != NULL)
		*uncovered_share_out = facts->base_rows > 0
			? Min(1.0, Max(0.0, (double) (facts->base_rows - facts->linked_rows)) / (double) facts->base_rows)
			: 0.0;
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
	const double fixed_startup = 16.0;
	const double io_equiv = bytes / (double) BLCKSZ;
	const double row_work = sift_preagg_elem_raw_budget(1, 1.0, SIFT_PREAGG_RAW_ROW_ELEMS);
	bool		has_dist = false;

	for (int j = 0; j < spec->naggs; j++)
		has_dist |= spec->agg[j].kind == SAGG_COUNT_DISTINCT || spec->agg[j].kind == SAGG_SUM_DISTINCT;
	return uncovered + boundary + fixed_startup + io_equiv +
		Max(cells, 1.0) * sift_preagg_elem_cube_per_cell(cube, has_dist) / row_work;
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

	const double linked_ratio = rows > 0.0 ? covered / rows : 0.0;

	cand->cube_ordinal = matched_cube;
	cand->linked_ratio = linked_ratio;
	cand->coverage = linked_ratio * stored_scale;
	cost->cube_ordinal = matched_cube;
	cost->linked_ratio = linked_ratio;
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

typedef struct PreaggCostWork
{
	PreaggCostMemo local;
	SiftDerivedPreaggCost cost;
	SiftPreaggCubeStats scaled[SIFT_PREAGG_MAX_CUBES];
	SiftRefusalCandidate cand;
	bool		covered;
	bool		pre_matched;
	bool		can_prune;
} PreaggCostWork;

static void
init_cost_work(PreaggCostWork *w, Relation index, double rows)
{
	memset(w, 0, sizeof(*w));
	w->cost = (SiftDerivedPreaggCost) {.rows = rows, .cube = -1, .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};
	w->cand = (SiftRefusalCandidate) {.indexoid = RelationGetRelid(index), .amoid = index->rd_rel->relam,
		.cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};
}

static const PreaggCostMemo *
load_ready_scaled(Relation heap, Relation index, Relation base, PreaggCostWork *w, double selectivity)
{
	const PreaggCostMemo *facts = cost_facts(heap, index, base, &w->local);
	const SiftPreaggIndexSpec *definition = facts->definition;

	if (!facts->ready || definition == NULL)
		return NULL;
	w->can_prune = definition->granularity == SIFT_PREAGG_GRANULE || facts->soa_pag2;
	scale_cube_stats(facts, definition, selectivity, w->can_prune, w->scaled);
	return facts;
}

static const PreaggCostMemo *
prepare_and_match_candidate(Relation heap, Relation index, Relation base, const SiftAggSpec *spec,
							double selectivity, bool is_map, PreaggCostWork *w,
							bool *hybrid_used, int *matched_cube, double *residual_frac,
							SiftMapCubeCoverage *map_cov)
{
	SiftF2Store *store = sift_f2_store_open(base);
	const PreaggCostMemo *facts;
	const SiftPreaggIndexSpec *definition = catalog_definition(heap, index, base, store, &w->local, &w->covered);

	if (w->covered && definition != NULL)
	{
		const bool	ok = is_map
			? sift_agg_map_preagg_plan_match(spec, base, definition, NULL, matched_cube, map_cov)
			: ((spec->ext == NULL || definition->granularity == SIFT_PREAGG_GRANULE) &&
			   bindable_quals(heap, index, base, store, spec, definition, NULL, NULL,
							  hybrid_used, matched_cube, residual_frac));

		if (!ok)
		{
			sift_agg_arm_candidate_refused("sift_preagg", &w->cand, AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index), true);
			return NULL;
		}
		w->pre_matched = true;
	}
	facts = load_ready_scaled(heap, index, base, w, selectivity);
	if (facts == NULL)
		return NULL;
	definition = facts->definition;
	if (!is_map && spec->ext != NULL && definition->granularity != SIFT_PREAGG_GRANULE)
	{
		sift_agg_arm_candidate_refused("sift_preagg", &w->cand, AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index), true);
		return NULL;
	}
	if (w->pre_matched && definition->plan.ncubes <= 1)
		return facts;
	if (is_map
		? sift_agg_map_preagg_plan_match(spec, base, definition, w->scaled, matched_cube, map_cov)
		: bindable_quals(heap, index, base, store, spec, definition, w->scaled,
						 facts->has_family_meta ? &facts->family_meta : NULL,
						 hybrid_used, matched_cube, residual_frac))
		return facts;
	sift_agg_arm_candidate_refused("sift_preagg", &w->cand, AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index), true);
	return NULL;
}

SiftDerivedPreaggCost
sift_agg_derived_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows, double selectivity)
{
	PreaggCostWork w;
	const PreaggCostMemo *facts;
	bool		hybrid_used = false;
	int			matched_cube = 0;
	double		residual_frac = 0.0;

	init_cost_work(&w, index, rows);
	facts = prepare_and_match_candidate(heap, index, base, spec, selectivity, false, &w,
										&hybrid_used, &matched_cube, &residual_frac, NULL);
	if (facts != NULL)
		price_matched_cube(index, facts, facts->definition, w.scaled, spec, groups, rows, selectivity,
						   w.can_prune, hybrid_used, matched_cube, residual_frac, &w.cand, &w.cost);
	return w.cost;
}

static bool
map_qual_constrains_leaf(const SiftAggSpec *spec, const int *first, int natt, int target_leaf)
{
	if (target_leaf < 0 || first == NULL || spec == NULL || spec->ext == NULL)
		return false;
	for (int d = 0; d < spec->ext->ndims; d++)
	{
		const SiftAggXDim *xd = &spec->ext->dim[d];

		if ((xd->mode == SAGG_J_RANGE_SMALL || xd->mode == SAGG_J_SEMI_EQUI ||
			 xd->mode == SAGG_J_INNER_EQUI) && xd->nkeys > 0 && xd->fsrc[0] == SAGG_SRC_ATTR &&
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
date_like_day(Oid typid, Datum d, double *out)
{
	switch (typid)
	{
		case DATEOID:
			*out = (double) DatumGetDateADT(d);
			return true;
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			*out = (double) DatumGetTimestamp(d) / (double) USECS_PER_DAY;
			return true;
		default:
			return false;
	}
}

static void
collect_date_bound(const Node *q, AttrNumber attno, Oid *typid,
				   bool *has_lo, double *lo, bool *has_hi, double *hi)
{
	const OpExpr *op;
	const Node *a,
			   *b;
	const Var  *v;
	const Const *c;
	bool		swapped = false;
	double		val;
	char	   *opname;

	if (IsA(q, BoolExpr) && ((const BoolExpr *) q)->boolop == AND_EXPR)
	{
		foreach_ptr(Node, arg, ((const BoolExpr *) q)->args)
			collect_date_bound(arg, attno, typid, has_lo, lo, has_hi, hi);
		return;
	}
	if (!IsA(q, OpExpr) || list_length(((const OpExpr *) q)->args) != 2)
		return;
	op = (const OpExpr *) q;
	a = strip_relabel((const Node *) linitial(op->args));
	b = strip_relabel((const Node *) lsecond(op->args));
	if (IsA(a, Var) && IsA(b, Const))
	{
		v = (const Var *) a;
		c = (const Const *) b;
	}
	else if (IsA(a, Const) && IsA(b, Var))
	{
		v = (const Var *) b;
		c = (const Const *) a;
		swapped = true;
	}
	else
		return;

	if (c->constisnull || v->varattno != attno)
		return;
	if (!date_like_day(c->consttype, c->constvalue, &val))
		return;

	opname = get_opname(op->opno);
	if (opname == NULL)
		return;
	if (strcmp(opname, "=") == 0)
	{
		*lo = *has_lo ? Max(*lo, val) : val;
		*hi = *has_hi ? Min(*hi, val) : val;
		*has_lo = *has_hi = true;
	}
	else if ((!swapped && (strcmp(opname, ">=") == 0 || strcmp(opname, ">") == 0)) ||
			 (swapped && (strcmp(opname, "<=") == 0 || strcmp(opname, "<") == 0)))
	{
		*lo = *has_lo ? Max(*lo, val) : val;
		*has_lo = true;
	}
	else if ((!swapped && (strcmp(opname, "<=") == 0 || strcmp(opname, "<") == 0)) ||
			 (swapped && (strcmp(opname, ">=") == 0 || strcmp(opname, ">") == 0)))
	{
		*hi = *has_hi ? Min(*hi, val) : val;
		*has_hi = true;
	}
	else
		return;
	*typid = c->consttype;
}

/*
 * Estimate the fraction of the table's date/timestamp range spanned by the
 * query's range/equality predicates, using pg_statistic histogram bounds.
 * Returns 1.0 when no date/timestamp column is bounded or stats are absent.
 */
static double
map_date_range_share(Relation heap, const SiftAggSpec *spec, const int *first, int natt,
					 const SiftPreaggCubeDesc *cube)
{
	double		best = 1.0;

	if (heap == NULL || spec == NULL || spec->ext == NULL || first == NULL || cube == NULL)
		return 1.0;

	for (AttrNumber attno = 1; attno <= natt; attno++)
	{
		Oid			typid = InvalidOid;
		bool		has_lo = false,
					has_hi = false,
					in_cube = false;
		double		lo = 0.0,
					hi = 0.0;

		for (int d = 0; d < cube->ndims; d++)
			if ((int) cube->dim_leaf[d] == first[attno])
			{
				in_cube = true;
				break;
			}
		if (!in_cube)
			continue;

		for (int pass = 0; pass < 3; pass++)
		{
			const List *quals = pass == 0 ? spec->fact_quals : pass == 1 ? spec->ext->where : spec->vqual;

			foreach_ptr(Node, q, quals)
				collect_date_bound(q, attno, &typid, &has_lo, &lo, &has_hi, &hi);
		}

		if (!has_lo || !has_hi || hi < lo)
		{
			/* Handle OR of date-bounded branches (e.g. UNION ALL arms). */
			foreach_ptr(Node, q, spec->fact_quals)
			{
				double		or_days = 0.0;
				bool		all_bounded = true;
				Oid			or_typ = InvalidOid;

				if (!IsA(q, BoolExpr) || ((const BoolExpr *) q)->boolop != OR_EXPR)
					continue;
				foreach_ptr(Node, br, ((const BoolExpr *) q)->args)
				{
					bool		blo = false,
								bhi = false;
					double		bl = 0.0,
								bh = 0.0;
					Oid			bt = InvalidOid;

					collect_date_bound(br, attno, &bt, &blo, &bl, &bhi, &bh);
					if (!blo || !bhi || bh < bl)
					{
						all_bounded = false;
						break;
					}
					or_days += (bh - bl + 1.0);
					or_typ = bt;
				}
				if (all_bounded && or_days > 0.0 && or_typ != InvalidOid)
				{
					lo = 0.0;
					hi = or_days - 1.0;
					typid = or_typ;
					has_lo = has_hi = true;
					break;
				}
			}
		}

		if (has_lo && has_hi && hi >= lo)
		{
			HeapTuple	stat = SearchSysCache3(STATRELATTINH,
											   ObjectIdGetDatum(RelationGetRelid(heap)),
											   Int16GetDatum(attno),
											   BoolGetDatum(false));

			if (HeapTupleIsValid(stat))
			{
				AttStatsSlot sslot;

				if (get_attstatsslot(&sslot, stat, STATISTIC_KIND_HISTOGRAM, InvalidOid,
									 ATTSTATSSLOT_VALUES) && sslot.nvalues >= 2)
				{
					double		tab_lo = 0.0,
								tab_hi = 0.0;

					if (date_like_day(typid, sslot.values[0], &tab_lo) &&
						date_like_day(typid, sslot.values[sslot.nvalues - 1], &tab_hi) &&
						tab_hi >= tab_lo)
					{
						double		share = (hi - lo + 1.0) / (tab_hi - tab_lo + 1.0);

						share = Min(Max(share, 0.0), 1.0);
						best = Min(best, share);
					}
					free_attstatsslot(&sslot);
				}
				ReleaseSysCache(stat);
			}
		}
	}
	return best;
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
	PreaggCostWork w;
	const PreaggCostMemo *facts;
	SiftMapCubeCoverage map_cov = {true, true};
	int			matched_cube = -1;

	init_cost_work(&w, index, rows);
	facts = prepare_and_match_candidate(heap, index, base, spec, selectivity, true, &w,
										NULL, &matched_cube, NULL, &map_cov);
	if (facts != NULL)
	{
		const SiftPreaggIndexSpec *definition = facts->definition;
		const SiftPreaggCubeDesc *cube = &definition->plan.cube[matched_cube];
		const int  *first = spec->is_table ? sift_f2_store_open(base)->att_first : sift_col_rel(base)->first;
		const int	natt = RelationGetNumberOfAttributes(base);
		const int	base_lead = !spec->is_table && sift_f2_rel(base)->nkey > 0 ? (int) sift_f2_rel(base)->key_cols[0] : -1;
		const int	cube_lead = cube->ndims > 0 ? (int) cube->dim_leaf[0] : -1;
		const bool	can_prune = w.can_prune &&
			(map_qual_constrains_leaf(spec, first, natt, base_lead) || map_qual_constrains_leaf(spec, first, natt, cube_lead));
		const double scan_share = facts->base_rows > 0
			? Min(rows / (double) facts->base_rows, 1.0)
			: selectivity;
		const double eff_share = (spec->key_share > 0.0 && spec->key_share < 1.0)
			? Min(scan_share, spec->key_share)
			: scan_share;
		const double prune_share = (can_prune && eff_share > 0.0 && eff_share < 1.0) ? eff_share : 1.0;
		const double linked_ratio = rows > 0.0 ? Min(rows, (double) facts->linked_rows) / rows : 0.0;
		const double cov_frac = (map_cov.dim_direct && map_cov.cal_aligned) ? linked_ratio : 0.0;

		const double stats_share = facts->has_family_meta
			? prune_share
			: Max(map_date_range_share(heap, spec, first, natt, cube), prune_share);

		scale_cube_stats(facts, definition, stats_share, can_prune || !facts->has_family_meta, w.scaled);
		if (map_has_lookup_dim(spec))
		{
			const double kept_cells = facts->has_family_meta && matched_cube < facts->family_meta.hdr.ncubes
				? (double) facts->family_meta.cube[matched_cube].cell_count * stats_share
				: (double) w.scaled[matched_cube].est_cells;
			const double summary_bytes = facts->has_family_meta && matched_cube < facts->family_meta.hdr.ncubes
				? (double) facts->family_meta.cube[matched_cube].stream_bytes * stats_share
				: (double) w.scaled[matched_cube].bytes;
			const double summary_pages = summary_bytes > 0.0 ? Max(ceil(summary_bytes / (double) BLCKSZ), 1.0) : 0.0;
			const uint64 est_rows = facts->base_rows > 0 ? facts->base_rows : (uint64) Max(rows, 1.0);
			const double match_frac = facts->base_rows > 0 ? selectivity : 1.0;
			bool		has_dist = false;
			SiftMapPreaggWorkEst est;
			double		total_work;

			for (int j = 0; j < spec->naggs; j++)
				has_dist |= spec->agg[j].kind == SAGG_COUNT_DISTINCT;
			est = sift_preagg_elem_work_est(cube, est_rows, match_frac, SIFT_PREAGG_RAW_ROW_ELEMS, kept_cells,
											has_dist);
			total_work = sift_preagg_stored_read_work(summary_pages, est.cell_work);
			if (est.exceeds_raw || (est.raw_budget > 0.0 && total_work >= est.raw_budget))
			{
				w.cost.cube_ordinal = w.cand.cube_ordinal = matched_cube;
				w.cost.linked_ratio = w.cand.linked_ratio = linked_ratio;
				w.cost.coverage = w.cand.coverage = cov_frac;
				w.cost.cube = matched_cube;
				w.cost.cost_veto = true;
				sift_agg_arm_candidate_refused("sift_preagg", &w.cand, AGG_REFUSE_COST, RelationGetRelationName(index), false);
				return w.cost;
			}
		}
		price_matched_cube(index, facts, definition, w.scaled, spec, groups, rows, selectivity, false, false, matched_cube, 0.0, &w.cand, &w.cost);
		w.cost.coverage = w.cand.coverage = cov_frac;
	}
	return w.cost;
}
