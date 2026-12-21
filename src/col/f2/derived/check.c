#include "postgres.h"
#include "core/u64set.h"

#include "access/genam.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_class.h"
#include "miscadmin.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"

#include "agg/refuse.h"
#include "col/f2/check_int.h"
#include "col/f2/derived/proj.h"
#include "col/f2/f2.h"
#include "col/f2/lookup/route.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/proj/proj.h"
#include "col/f2/scope/scope.h"
#include "core/check.h"
#include "core/errctx.h"
#include "core/f2/inspect.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/sql/inspect_ops.h"

typedef struct DerivedCheckCtx
{
	Relation    heap;
	Relation    index;
} DerivedCheckCtx;

#ifdef SIFT_TESTING
int			sift_test_check_base_walks = 0;
int			sift_test_check_base_dirs = 0;
#endif

/* A base part the deletion vector of a packed pre-aggregate is bounded by, as one walk of the base manifest found it */
typedef struct BasePart
{
	uint64		gen;
	bool		found;
	SiftPartDesc desc;
	uint32		part_id;
} BasePart;

static bool
packed_dv_root(const SiftDerivedRecord *r)
{
	return r->link.derived_gen != 0 && r->granule == 0 && !(r->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD);
}

static bool
collect_base_parts(Relation base, const SiftPartitionEntry *entry, void *arg)
{
	HTAB	   *wanted = arg;
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(base, entry, &np);

	for (int p = 0; p < np; p++)
	{
		BasePart   *match = hash_search(wanted, &parts[p].part_gen, HASH_FIND, NULL);

		if (match != NULL && !match->found)
		{
			match->found = true;
			match->desc = parts[p];
			match->part_id = (uint32) entry->part_id;
		}
	}
	pfree(parts);
	return false;
}

static HTAB *
read_base_parts(Relation base, const SiftDerivedLedger *ledger, MemoryContext cx)
{
	HASHCTL		ctl = {.keysize = sizeof(uint64),.entrysize = sizeof(BasePart),.hcxt = cx};
	HTAB	   *wanted = hash_create("sift check packed DV base parts", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);

	for (int i = 0; i < ledger->n; i++)
	{
		const SiftDerivedRecord *r = &ledger->records[i];

		if (packed_dv_root(r))
		{
			BasePart   *match = hash_search(wanted, &r->link.src_gen, HASH_ENTER, NULL);

			match->found = false;
		}
	}
	(void) sift_manifest_any_partition(base, collect_base_parts, wanted);
#ifdef SIFT_TESTING
	sift_test_check_base_walks++;
#endif
	return wanted;
}

static const SiftGranuleDesc *
check_base_dir(Relation index, Relation base, const SiftDerivedLedger *ledger, HTAB *parts, uint64 gen, uint32 ngranules)
{
	const BasePart *match = hash_search(parts, &gen, HASH_FIND, NULL);
	SiftPart   *bpart;

	if (!match->found)
	{
		if (sift_col_meta_read(base).manifest_version <= ledger->header.synced_base_manifest_version)
			SIFT_SEG_CORRUPT(index, gen, "The packed pre-aggregate names a base part that is gone.");
		return NULL;
	}
	bpart = sift_part_open_desc(base, &match->desc, match->part_id);
	if (bpart->hdr.ngranules != ngranules &&
		!(!ledger->header.synced_base_manifest_version && ledger->resume.src_gen == gen &&
		  ledger->resume.granule == ngranules && ngranules < bpart->hdr.ngranules))
		SIFT_SEG_CORRUPT(index, gen, "The packed pre-aggregate granule count differs from its base part.");
#ifdef SIFT_TESTING
	sift_test_check_base_dirs++;
#endif
	return sift_part_granule_dir(base, bpart);
}

static void
check_storage(void *arg)
{
	const DerivedCheckCtx *ctx = arg;
	Relation    index = ctx->index;
	SiftAmKind  kind = sift_derived_kind(index->rd_rel->relam);
	bool        guarded;
	SiftColMetaPageData meta;
	SiftDerivedLedger ledger;
	SiftProjPartSpec proj_layout;
	uint64      rows = 0;
	uint64      bytes = 0;
	uint64      slack = 0;
	SiftDerivedBase dv_base = {0};
	bool        check_dv;
	bool        dv_base_matches = false;
	bool        base_guarded = false;
	HTAB       *base_parts = NULL;
	MemoryContext part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift check derived part");

	if (kind == SIFT_AM_PROJ)
	{
		SiftDerivedBase base = sift_derived_bind(ctx->heap, index);
		SiftProjColumns cols;
		SiftProjSpec proj_spec;

		if (base.rel == NULL)
			SIFT_CORRUPT(index, "The derived projection has no covering base relation.");
		cols = sift_proj_columns_of_store(base.rel, base.store);
		if (!sift_derived_proj_spec(index, &base, &cols, &proj_spec, false))
		{
			sift_derived_base_close(&base, ctx->heap);
			SIFT_CORRUPT(index, "The derived projection definition does not match its base relation.");
		}
		sift_proj_part_spec(base.store, &proj_spec, &cols, &proj_layout);
		sift_derived_base_close(&base, ctx->heap);
	}
	guarded = sift_horizon_read_guard(index);
	meta = sift_col_meta_read(index);
	sift_derived_ledger_read(index, &meta, &ledger, false);
	check_dv = kind == SIFT_AM_PREAGG && ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
	if (check_dv)
	{
		dv_base = sift_derived_bind(ctx->heap, index);
		dv_base_matches = dv_base.rel != NULL &&
			dv_base.rel->rd_locator.relNumber == ledger.header.base_relnumber &&
			dv_base.rel->rd_locator.spcOid == ledger.header.base_spc_oid;
		if (dv_base_matches)
			base_guarded = sift_horizon_read_guard(dv_base.rel);
	}
	SiftU64Set	seen_gens;

	sift_u64set_init(&seen_gens, (uint64) Max(ledger.n, 1));
	for (int i = 0; i < ledger.n; i++)
	{
		const SiftDerivedRecord *r = &ledger.records[i];
		SiftPart   *part;
		int         n;
		MemoryContext saved;

		CHECK_FOR_INTERRUPTS();
		if (r->link.derived_gen == 0)
			continue;
		if (!sift_u64set_add(&seen_gens, r->link.derived_gen))
		{
			if (!sift_derived_is_synthetic_gen(r->link.src_gen) && !(r->link.flags & SIFT_DERIVED_RETAINED))
				rows += r->part.nrows;
			continue;
		}
		saved = MemoryContextSwitchTo(part_cx);
		part = sift_part_open_desc(index, &r->part, sift_derived_part_id(index));
		if ((r->part.flags & SIFT_PART_FLAG_SCOPE) != 0)
		{
			SiftScopeMeta scope;

			if (!sift_f2_scope_open_part(index, part, &scope, 0))
				SIFT_CORRUPT(index, "The scope summary of the derived index is damaged.");
			if (scope.absorbed.len > 0)
			{
				SiftDerivedBase base = sift_derived_bind(ctx->heap, index);

				if (base.rel == NULL)
					SIFT_CORRUPT(index, "The scope summary leaves out deleted rows of a base relation it has no more.");
				sift_f2s_absorbed_verify(index, base.rel, &scope);
				sift_derived_base_close(&base, ctx->heap);
			}
			sift_scope_meta_close(&scope);
		}
		else if (sift_lookup_route_gen(r->link.src_gen))
		{
			const SiftSecDirEntry *rsec = sift_part_section(part, SEC_LOOKUP_ROUTE);
			const char *rerr;

			if (rsec == NULL)
				SIFT_CORRUPT(index, "A lookup routing directory part has no routing section.");
			rerr = sift_lookup_route_validate(sift_part_view_section(index, part, rsec),
											  sift_part_section_length(index, part, rsec));
			if (rerr != NULL)
				SIFT_CORRUPT(index, "The lookup routing directory is damaged: %s.", rerr);
		}
		else if (kind == SIFT_AM_PREAGG)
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
			if (check_dv && (packed_dv_root(r) || (r->link.flags & SIFT_DERIVED_BATCH_DV)))
			{
				const bool	batch_dv = (r->link.flags & SIFT_DERIVED_BATCH_DV) != 0;
				const SiftGranuleDesc *dir = NULL;
				uint32 ngranules = part->hdr.ngranules;
				uint64 nrows = part->hdr.nrows;
				uint32 base_ng = ngranules;

				if (!batch_dv)
				{
					ngranules = sift_derived_granule_span(r);
					for (int j = i + 1; j < ledger.n && ledger.records[j].link.src_gen == r->link.src_gen; j++)
					{
						ngranules += sift_derived_granule_span(&ledger.records[j]);
						nrows += ledger.records[j].part.nrows;
					}
					base_ng = ngranules;
				}
				else if (sift_part_section(part, SEC_DELVEC) != NULL && dv_base_matches)
				{
					const SiftDerivedRecord *first = sift_derived_record(&ledger, r->link.src_gen);

					base_ng = 0;
					for (const SiftDerivedRecord *cur = first; cur != NULL &&
						 cur < ledger.records + ledger.n && cur->link.src_gen == r->link.src_gen; cur++)
						base_ng += sift_derived_granule_span(cur);
				}
				if (sift_part_section(part, SEC_DELVEC) != NULL)
				{
					if (dv_base.rel == NULL)
						SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "The packed pre-aggregate deletion vector has no base index.");
					if (dv_base_matches)
					{
						if (base_parts == NULL)
							base_parts = read_base_parts(dv_base.rel, &ledger, saved);
						dir = check_base_dir(index, dv_base.rel, &ledger, base_parts, r->link.src_gen, base_ng);
						if (batch_dv && dir != NULL)
							dir += sift_derived_payload_base_granule(r);
					}
				}
				(void) sift_preagg_packed_dv(index, r, part, ngranules, nrows, dir);
			}
		}
		else if (kind == SIFT_AM_PROJ)
		{
			SiftPartitionEntry e = {.part_id = sift_derived_part_id(index)};
			uint64      granules = 0;
			uint64      part_rows = 0;

			sift_f2_check_part(index, &proj_layout.spec, &e, &r->part, &granules, &part_rows);
		}
		else if (sift_part_section(part, SEC_SCOPE_COW_CHUNK) == NULL && sift_part_section(part, SEC_SCOPE_COW_EM) == NULL &&
				 sift_part_section(part, SEC_SCOPE_COW_MM) == NULL)
			SIFT_CORRUPT(index, "A derived scope part has no scope summary or chunk.");
		(void) sift_part_blocks(part, &n);
		if (!sift_derived_is_synthetic_gen(r->link.src_gen) && !(r->link.flags & SIFT_DERIVED_RETAINED))
			rows += r->part.nrows;
		bytes += r->part.nbytes;
		if (r->part.nbytes > 0)
			slack += (uint64) (SIFT_PAYLOAD_PAGES(r->part.nbytes) * BLCKSZ - r->part.nbytes);
		MemoryContextSwitchTo(saved);
		MemoryContextReset(part_cx);
	}
	sift_u64set_free(&seen_gens);
	MemoryContextDelete(part_cx);
	if (base_parts != NULL)
		hash_destroy(base_parts);
	if (check_dv)
	{
		sift_horizon_read_unguard(dv_base.rel, base_guarded);
		sift_derived_base_close(&dv_base, ctx->heap);
	}
	if (((meta.common.ro_compat_flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS) == 0 && rows != ledger.header.total_linked_rows) || ledger.header.total_linked_rows != meta.total_rows ||
		bytes != ledger.header.total_derived_bytes || bytes != meta.total_bytes ||
		(ledger.has_diag && slack != ledger.total_slack_bytes))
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
	SiftErrCtx	err;
	Relation    heap = table_open(IndexGetRelation(indexoid, false), AccessShareLock);
	Relation    index;
	DerivedCheckCtx ctx;

	sift_inspect_maintain_table_acl(heap);
	sift_refuse_partitioned_index(get_rel_relkind(indexoid) == RELKIND_PARTITIONED_INDEX, get_rel_name(indexoid));
	index = index_open(indexoid, AccessShareLock);
	sift_inspect_require_ready(index);
	ctx = (DerivedCheckCtx) {heap, index};
	sift_errctx_push_diagnostic(&err, indexoid);
	if (sift_check_step(ck, SIFT_CHECK_WHOLE, check_fsm, index) &&
		sift_check_step(ck, SIFT_CHECK_WHOLE, check_storage, &ctx))
		(void) sift_check_step(ck, SIFT_CHECK_WHOLE, check_blocks, index);
	sift_errctx_pop(&err);
	index_close(index, AccessShareLock);
	table_close(heap, AccessShareLock);
}
