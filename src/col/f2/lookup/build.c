#include "postgres.h"

#include "common/hashfn.h"
#include "utils/hsearch.h"
#include "utils/snapmgr.h"

#include "col/api/rel.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/build.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/lookup/raw_cube.h"
#include "col/f2/preagg/elem.h"
#include "col/f2/preagg/image.h"
#include "col/f2/preagg/v2_int.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#define DERIVED_ELEMENT_BYTES 128
#define DERIVED_ROW_SLACK (UINT64CONST(2) << 20)

typedef enum LookupWriter
{
	LOOKUP_WRITER_NONE,
	LOOKUP_WRITER_ADD,
	LOOKUP_WRITER_COPY,
	LOOKUP_WRITER_REMAP,
} LookupWriter;

/* What wrote the cells of a slot: derived from base rows, or copied or remapped from granule src_granule of a stored record */
typedef struct LookupSlotWriter
{
	uint64		src_part_gen;
	uint32		src_granule;
	LookupWriter path;
} LookupSlotWriter;

struct SiftDerivedListBuild
{
	MemoryContext cx;
	MemoryContext granule;
	SiftDerivedListCache *cache;
	bool		owns_cache;
	uint32		part_id;
	SiftDerivedListHdr h;
	const SiftColSchema *schema;
	uint8	   *row_card;
	const SiftPreaggDecl *decl;
	int			ncols;
	HTAB	   *dict[2];
	SiftPartBuf dict_entries[2];
	uint64		dict_bytes[2];
	SiftPreaggBuild *pa;
	SiftPreaggBudget budget;
	bool		skip;
	bool		explicit_plan;
	uint8	   *dependent;
	uint32		ndependent;
	SiftLookupDepsWriter *deps_writer;
	uint32		spec_sig;
	uint64		spec64;
	SiftRdepBuilder rdep;
	SiftLookupRawCubeBuild *raw_cube;
	const SiftPreaggPlan *raw_plan;
	uint32		raw_ng;
	uint64		raw_cap;
	uint64		base_bytes;
	SiftSecInput *deps_sec_out;
	SiftSecInput *raw_sec_out;
	bool	   *deps_has_refs_out;
	LookupSlotWriter *writers;
	uint32		nwriters;
};

static void
note_writer(SiftDerivedListBuild *b, uint32 slot, LookupWriter path, const SiftDerivedListPart *src, uint32 g)
{
	if (slot >= b->nwriters)
	{
		const uint32 n = Max(slot + 1, b->nwriters * 2);

		b->writers = b->writers == NULL ? MemoryContextAllocZero(b->cx, n * sizeof(*b->writers)) :
			repalloc0_array(b->writers, LookupSlotWriter, b->nwriters, n);
		b->nwriters = n;
	}
	b->writers[slot] = (LookupSlotWriter) {.src_part_gen = src ? src->part->hdr.part_gen : 0,.src_granule = g,.path = path};
}

static HTAB *
dict_hash_create(MemoryContext cx)
{
	return sift_lookup_dict_create(cx, "sift derived dictionary");
}

static bool
list_lookup_enabled(Relation index)
{
	return sift_list_lookup_option(index) != NULL && !sift_preagg_decl_disabled(sift_col_options_preagg(index));
}

static SiftDerivedListBuildView
prepare_view(Relation index, const SiftListLookupSource *binding)
{
	SiftDerivedListBuildView view = {0};
	SiftListLookupResolved r = {0};
	MemoryContext parent = CurrentMemoryContext;
	SiftListLookupSource source;
	MemoryContext cx,
				old;

	if (binding != NULL ? binding->decl == NULL : !list_lookup_enabled(index))
		return view;
	cx = sift_mem_allocset_create(parent, "sift derived list snapshot");
	old = MemoryContextSwitchTo(cx);
	source = binding != NULL ? *binding : sift_list_lookup_source(index);
	view.status = sift_list_lookup_resolve(&source, &r, false, NULL);
	if (view.status == SIFT_LOOKUP_OK)
	{
		view = sift_derived_cache_prepare_view(&r, parent);
		if (view.snapshot && r.where)
			view.where = MemoryContextStrdup(parent, r.where);
	}
	sift_list_lookup_resolved_close(&r, view.probe ? NoLock : AccessShareLock);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	if (view.snapshot)
		view.cx = parent;
	return view;
}

SiftDerivedListBuildView
sift_derived_list_prepare(Relation index)
{
	return prepare_view(index, NULL);
}

static const char *
lookup_stage(SiftLookupStatus status)
{
	switch (status)
	{
		case SIFT_LOOKUP_BUSY:		return "lock acquisition";
		case SIFT_LOOKUP_BIND:		return "relation and column resolution";
		case SIFT_LOOKUP_PREDICATE: return "predicate preparation";
		case SIFT_LOOKUP_JOURNAL:	return "journal validation";
		case SIFT_LOOKUP_SNAPSHOT:	return "snapshot acquisition";
		case SIFT_LOOKUP_PROBE:		return "probe planning";
		case SIFT_LOOKUP_CACHE:		return "cache initialization";
		case SIFT_LOOKUP_OK:		pg_unreachable();
	}
	pg_unreachable();
}

static void
lookup_unavailable(const SiftListLookupSource *source, SiftLookupStatus status)
{
	ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
					errmsg("could not open the list_lookup cache for index \"%s\"", RelationGetRelationName(source->index)),
					errdetail("Failed at %s for relations \"%s\" and \"%s\".", lookup_stage(status),
							  source->decl->relation[0], source->decl->relation[1]),
					errhint("Check the lookup tables and their key journals. A large lookup table needs a matching btree index.")));
}

SiftDerivedListBuildView
sift_derived_list_prepare_on(const SiftListLookupSource *source, bool defer_busy)
{
	SiftDerivedListBuildView view = prepare_view(source->index, source);

	if (view.status != SIFT_LOOKUP_OK)
	{
		sift_derived_list_view_end(&view);
		if (!defer_busy || (view.status != SIFT_LOOKUP_BUSY && view.status != SIFT_LOOKUP_SNAPSHOT))
			lookup_unavailable(source, view.status);
	}
	return view;
}

static uint8 *
derived_row_card(Relation index, const SiftColSchema *schema, int ncols, const Bitmapset *pk, const uint8 *int_card, const SiftRows *rows)
{
	uint8	   *card = palloc0_array(uint8, ncols);

	for (int c = 0; c < ncols; c++)
	{
		const SiftColDef *d = &schema->cols[c];
		const int	att = index->rd_index->indkey.values[d->attno - 1];

		if (d->parent >= 0 || d->kind != SIFT_COLK_SCALAR || sift_col_def_is_wide(d) ||
			(d->flags & SIFT_COLD_DERIVED) || bms_is_member(att - FirstLowInvalidHeapAttributeNumber, pk))
			continue;
		if (d->type == SIFT_COLT_TEXT)
			card[c] = 1;		/* use the part dictionary cardinality */
		else if (d->type == SIFT_COLT_INT2 || d->type == SIFT_COLT_INT4 || d->type == SIFT_COLT_INT8 || d->type == SIFT_COLT_BOOL)
		{
			if (int_card != NULL)
				card[c] = int_card[c];
			else if (rows != NULL)
				card[c] = sift_pag_sample_distinct(&rows->cols[c], rows->nrows, SIFT_PAG_DERIVED_CARD);
		}
	}
	return card;
}

SiftDerivedListCache *
sift_derived_list_view_cache(const SiftListLookupSource *source, int ncols, SiftDerivedListBuildView *view)
{
	SiftDerivedListCache *cache;

	if (view == NULL || view->snapshot == NULL || view->cache_failed)
		return NULL;
	if (view->cache != NULL && view->cache->ncols == ncols)
		return view->cache;
	cache = sift_derived_cache_open(source, ncols, view, NULL,
									view->cx ? view->cx : CurrentMemoryContext, NULL);
	if (cache == NULL)
	{
		view->cache_failed = true;
		return NULL;
	}
	if (view->cache == NULL)
		view->cache = cache;
	return cache;
}

static SiftDerivedListBuild *
begin(const SiftListLookupSource *source, int ncols, SiftDerivedListBuildView *view)
{
	MemoryContext cx,
				old;
	SiftDerivedListBuild *b;
	SiftDerivedListCache *cache = NULL;
	bool		owns_cache = false;

	if (view ? !view->snapshot || view->cache_failed : source->decl == NULL)
		return NULL;
	if (view != NULL)
	{
		cache = sift_derived_list_view_cache(source, ncols, view);
		if (cache == NULL)
			return NULL;
	}
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived list build");
	old = MemoryContextSwitchTo(cx);
	if (!cache)
	{
		cache = sift_derived_cache_open(source, ncols, view, NULL, cx, NULL);
		if (!cache)
		{
			MemoryContextSwitchTo(old);
			MemoryContextDelete(cx);
			return NULL;
		}
		owns_cache = true;
	}
	b = palloc0(sizeof(*b));
	b->cx = cx;
	b->granule = sift_mem_allocset_create(cx, "sift derived list granule");
	b->cache = cache;
	b->owns_cache = owns_cache;
	b->part_id = ++cache->next_part_id;
	b->h = cache->h;
	b->spec_sig = sift_lookup_spec_sig(b->h.lk_attr_attnum, b->h.lk_key_attnum[0], b->h.lk_key_attnum[1]);
	b->spec64 = sift_kj_make_spec(b->h.lk_attr_attnum, b->h.lk_key_attnum[0], b->h.lk_key_attnum[1]);
	b->schema = source->schema;
	b->ncols = ncols;
	for (int i = 0; i < b->h.n_out; i++)
		b->dict[i] = dict_hash_create(cx);
	MemoryContextSwitchTo(old);
	return b;
}

SiftDerivedListBuild *
sift_derived_list_begin(Relation index, int ncols, const SiftPreaggDecl *decl, SiftDerivedListBuildView *view,
						const uint8 *int_card, const SiftRows *rows)
{
	SiftListLookupSource source;
	SiftDerivedListBuild *b;

	if (!list_lookup_enabled(index))
		return NULL;
	source = sift_list_lookup_source(index);
	b = begin(&source, ncols, view);
	if (b != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(b->cx);

		b->decl = decl;
		b->row_card = derived_row_card(index, b->schema, ncols, b->cache->fact_pk, int_card, rows);
		MemoryContextSwitchTo(old);
	}
	return b;
}

SiftDerivedListBuild *
sift_derived_list_begin_on_view(const SiftListLookupSource *source, const SiftPreaggPlan *plan, uint32 ng,
							   SiftDerivedListBuildView *view, bool track_granules, bool emit_raw_cube, uint64 cap)
{
	SiftDerivedListBuild *b = begin(source, plan->ncols, view);
	SiftPreaggPlan definition = *plan;
	MemoryContext old;

	if (b == NULL) lookup_unavailable(source, SIFT_LOOKUP_CACHE);
	if (track_granules) b->deps_writer = sift_deps_writer_begin(ng, &b->h, cap);
	old = MemoryContextSwitchTo(b->cx);
	definition.ncols += b->h.n_out;
	b->explicit_plan = true;
	if (track_granules)
	{
		b->h.flags |= SIFT_DERIVED_LIST_BYPASS_ONLY;
		b->dependent = palloc0(sift_derived_list_dependency_bytes(ng));
		sift_rdep_builder_init(&b->rdep, b->cx, Min(UINT64_C(8) << 20, cap / 4) * 2);
		if (emit_raw_cube)
		{
			b->raw_plan = plan;
			b->raw_ng = ng;
			b->raw_cap = Min(cap / 4, UINT64_C(4) << 20);
			b->raw_cube = sift_lookup_raw_begin(b->cx, plan, &b->h, ng, b->raw_cap, false);
		}
	}
	b->budget = (SiftPreaggBudget) {.slack = SIFT_PAG_BUDGET_SLACK,.cap = cap};
	b->pa = sift_preagg_v2_begin(&definition, ng, &b->budget);
	MemoryContextSwitchTo(old);
	return b;
}

static bool
dict_intern(SiftDerivedListBuild *b, int i, const char *p, uint32 len, uint32 hash, uint32 *code_out)
{
	if (!sift_lookup_dict_intern(b->dict[i], &b->dict_entries[i], &b->dict_bytes[i],
								 b->cx, p, len, hash, code_out))
	{
		b->skip = true;
		return false;
	}
	return true;
}

typedef struct LookupRefs
{
	HTAB	   *seen;
	SiftPartBuf record;
	SiftPartBuf gran_refs;
	SiftGranDepsBuf deps;
	bool		complete;
} LookupRefs;

static void
remember_ref(SiftDerivedListBuild *b, uint32 g, LookupRefs *refs, int64 fk, const SiftDerivedLookupKey *key, const SiftDerivedLookupEntry *entry)
{
	SiftDerivedListRef ref = {.fk = fk};
	uint64		bytes = sizeof(ref);

	for (int i = 0; i < 2; i++)
	{
		const SiftDerivedStr *out = entry != NULL && i < b->h.n_out ? entry->out[i] : NULL;

		ref.key_len[i] = key->p[i + 1] != NULL ? key->len[i + 1] : PG_UINT32_MAX;
		ref.out_len[i] = out != NULL ? out->len : PG_UINT32_MAX;
		bytes += (uint64) key->len[i + 1] + (out != NULL ? out->len : 0);
	}
	const uint64 max_bytes = sift_deps_writer_max_bytes(b->deps_writer);
	const uint64 used_bytes = sift_deps_writer_used_bytes(b->deps_writer);

	if (bytes > max_bytes)
	{
		refs->complete = false;
		return;
	}
	refs->record.len = 0;
	sift_part_buf_append(&refs->record, &ref, sizeof(ref));
	for (int i = 0; i < 2; i++)
		if (key->p[i + 1] != NULL)
			sift_part_buf_append(&refs->record, key->p[i + 1], key->len[i + 1]);
	for (int i = 0; entry != NULL && i < b->h.n_out; i++)
		if (entry->out[i] != NULL)
			sift_part_buf_append(&refs->record, entry->out[i]->data, entry->out[i]->len);
	{
		const SiftLookupDictKey dkey = {refs->record.data, refs->record.len,
			hash_bytes((const unsigned char *) refs->record.data, refs->record.len)};
		SiftLookupDictEntry *saved;
		char	   *copy;

		if (hash_search(refs->seen, &dkey, HASH_FIND, NULL) != NULL)
			return;
		if (used_bytes + refs->gran_refs.len + bytes > max_bytes)
		{
			refs->complete = false;
			return;
		}
		copy = palloc(bytes);
		memcpy(copy, dkey.p, bytes);
		saved = hash_search(refs->seen, &dkey, HASH_ENTER, NULL);
		saved->key.p = copy;
		sift_part_buf_append(&refs->gran_refs, copy, bytes);
		sift_gran_deps_add_fk(&refs->deps, fk);
		sift_rdep_add_i64(&b->rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, b->spec64, fk, g);
		if (key->p[0] != NULL)
		{
			uint64		mh = sift_map_key_hash(b->spec_sig, key->p[0], key->len[0],
											   key->p[1], key->len[1], key->p[2], key->len[2]);

			sift_gran_deps_add_map(&refs->deps, (int64) mh);
			sift_rdep_add_composite(&b->rdep, SIFT_RDEP_DOMAIN_LOOKUP_MAP, b->spec64, mh,
									key->p[0], key->len[0], key->p[1], key->len[1], key->p[2], key->len[2], g);
		}
	}
}

static bool
derive(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, const SiftDictEnc *const *dicts, int nrows, const bool *selected, SiftColIn *out, bool *dependent, LookupRefs *refs)
{
	SiftDerivedListCache *c = b->cache;
	const SiftColIn *fk = &cols[c->r.fk];
	const SiftColIn *list = &cols[c->r.group];
	const SiftColIn *flag = c->r.bypass >= 0 ? &cols[c->r.bypass] : NULL;
	uint32		base = list->eoff[0];
	uint32		n = list->eoff[nrows] - base;
	uint32	   *code[2];
	bool	   *null[2];

	for (int i = 0; i < b->h.n_out; i++)
	{
		code[i] = palloc0_array(uint32, Max(n, 1));
		null[i] = palloc_array(bool, Max(n, 1));
		out[i] = (SiftColIn) {.kind = SIFT_CELL_STR,.group1 = b->h.list_group1,.dcode = code[i],.isnull = null[i]};
	}
	sift_derived_cache_prefetch_entities(c, fk, flag, nrows, selected, b->granule);
	for (int row = 0; row < nrows; row++)
	{
		uint8		tag = flag && flag->tag ? flag->tag[row] : 0;
		bool		bypass = flag && sift_key_row_present(flag->isnull && flag->isnull[row], tag);
		const bool	fk_null = fk->isnull && fk->isnull[row];
		const SiftDerivedStr *attr = NULL;

		if (selected != NULL && !selected[row])
			continue;
		if (!bypass && list->eoff[row] != list->eoff[row + 1])
			*dependent = true;
		if (!bypass && !fk_null && !sift_derived_cache_entity(c, fk->i[row], &attr))
			return false;

		for (uint32 e = list->eoff[row] - base; e < list->eoff[row + 1] - base; e++)
		{
			SiftDerivedLookupKey key = {0};
			SiftDerivedLookupEntry scratch;
			SiftDerivedLookupEntry *entry = NULL;

			if (attr)
			{
				key.p[0] = attr->data;
				key.len[0] = attr->len;
			}
			for (int i = 0; i < 2 && c->r.raw[i] >= 0; i++)
				(void) sift_lookup_elem_str(&cols[c->r.raw[i]], dicts[c->r.raw[i]], (uint32) e, &key.p[i + 1], &key.len[i + 1]);
			if (key.p[0] && key.p[1] && (!c->r.key[1] || key.p[2]))
				entry = sift_derived_cache_probe(c, &key, &scratch);
			if (entry && entry->invalid)
				return false;
			if (refs->complete && !bypass && !fk_null && key.p[1] != NULL && (!c->r.key[1] || key.p[2] != NULL))
				remember_ref(b, g, refs, fk->i[row], &key, entry);
			if (!bypass && entry && entry != &scratch)
			{
				if (entry->dict_gen != b->part_id)
				{
					for (int i = 0; i < b->h.n_out; i++)
						if (entry->out[i] &&
							!dict_intern(b, i, entry->out[i]->data, entry->out[i]->len, entry->out[i]->hash, &entry->dict_code[i]))
							return false;
					entry->dict_gen = b->part_id;
				}
				for (int i = 0; i < b->h.n_out; i++)
				{
					null[i][e] = entry->out[i] == NULL;
					if (entry->out[i])
						code[i][e] = entry->dict_code[i];
				}
				continue;
			}
			for (int i = 0; i < b->h.n_out; i++)
			{
				const char *p = bypass ? key.p[i + 1] : (entry && entry->out[i] ? entry->out[i]->data : NULL);
				uint32		len = bypass ? key.len[i + 1] : (entry && entry->out[i] ? entry->out[i]->len : 0);
				uint32		hash;

				null[i][e] = p == NULL;
				if (!p)
					continue;
				hash = !bypass && entry && entry->out[i] ? entry->out[i]->hash : sift_derived_str_hash(p, len);
				if (!dict_intern(b, i, p, len, hash, &code[i][e]))
					return false;
			}
		}
	}
	return true;
}

static bool
derive_granule_ok(const SiftDerivedListBuild *b, const SiftColIn *cols, int nrows, const bool *selected)
{
	const SiftListLookupResolved *r = &b->cache->r;
	const SiftColIn *list = &cols[r->group];
	const int	leaves[] = {r->fk, r->group, r->bypass, r->raw[0], r->raw[1]};

	for (int i = 0; i < lengthof(leaves); i++)
	{
		const int	leaf = leaves[i];
		const uint8 *tags = leaf >= 0 ? cols[leaf].tag : NULL;
		for (int row = 0; tags != NULL && row < nrows; row++)
		{
			const uint32 first = i < 3 ? row : list->eoff[row] - list->eoff[0];
			const uint32 end = i < 3 ? row + 1 : list->eoff[row + 1] - list->eoff[0];

			if (selected != NULL && !selected[row])
				continue;
			for (uint32 j = first; j < end; j++)
				if (i == 2 ? tags[j] == SIFT_COLTAG_UNSURE : tags[j] != 0 && tags[j] != SIFT_COLTAG_JNULL)
					return false;
		}
	}
	return true;
}

void
sift_derived_list_use_cubes(SiftDerivedListBuild *b, const SiftPreaggPart *pp)
{
	SiftPreaggPlan plan = {.ncubes = pp->hdr.ncubes,.ncols = b ? b->ncols + b->h.n_out : 0};
	MemoryContext old;

	if (!b)
		return;
	plan.exempt = (UINT64_C(1) << plan.ncubes) - 1;
	for (int k = 0; k < plan.ncubes; k++)
	{
		plan.cube[k] = pp->cube[k];
		for (int d = 0; d < plan.cube[k].ndims; d++)
			if (plan.cube[k].dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE)
				plan.cube[k].dim_leaf[d] += b->ncols - SIFT_DERIVED_LEAF_BASE;
	}
	old = MemoryContextSwitchTo(b->cx);
	b->budget.slack = DERIVED_ROW_SLACK;
	b->pa = sift_preagg_v2_begin(&plan, 1, &b->budget);
	MemoryContextSwitchTo(old);
}

static void
mark_dependent(SiftDerivedListBuild *b, uint32 g)
{
	b->h.flags &= ~SIFT_DERIVED_LIST_BYPASS_ONLY;
	if (b->dependent != NULL)
	{
		b->dependent[g / 8] |= UINT8_C(1) << (g % 8);
		b->ndependent++;
	}
}

typedef struct LookupCopy
{
	SiftDerivedListBuild *build;
	const SiftDerivedListPart *src;
	const uint32 *const *base_codes;
} LookupCopy;

static bool
copy_key(void *arg, int leaf, int64 *key)
{
	const LookupCopy *copy = arg;
	int			dleaf;
	const SiftPartDict *dict;
	uint32		code, off, len;

	if (leaf < SIFT_DERIVED_LEAF_BASE)
	{
		if (copy->base_codes != NULL && copy->base_codes[leaf] != NULL)
			*key = copy->base_codes[leaf][*key];
		return true;
	}
	dleaf = leaf - SIFT_DERIVED_LEAF_BASE;
	dict = &copy->src->dict[dleaf];
	if ((uint64) *key >= dict->n)
		SIFT_SEG_CORRUPT(copy->src->source, copy->src->preagg->part->hdr.part_gen,
						 "The derived list cell uses a code outside its dictionary.");
	off = dict->off[*key];
	len = dict->off[*key + 1] - off;
	if (!dict_intern(copy->build, dleaf, dict->bytes + off, len, sift_derived_str_hash(dict->bytes + off, len), &code))
		return false;
	*key = code;
	return true;
}

bool
sift_derived_list_build_granule_current(SiftDerivedListBuild *b, const SiftDerivedListPart *src, uint32 g)
{
	const bool	unchanged = sift_lookup_granule_current_rdep(src, g, b->cache);

	MemoryContextReset(b->cache->scratch_cx);
	return unchanged;
}

uint64
sift_derived_list_used(const SiftDerivedListBuild *b)
{
	return b->budget.used_exempt + b->budget.used[0] + b->budget.used[1] +
		b->dict_bytes[0] + b->dict_bytes[1];
}

bool
sift_derived_list_copy_granule_remap(SiftDerivedListBuild *b, const SiftDerivedListPart *src, const char *section,
									 uint32 g, uint32 slot, const SiftGranuleDesc *gd,
									 const uint32 *const *base_codes, bool recompute_routes)
{
	LookupCopy copy = {.build = b, .src = src, .base_codes = base_codes};

	SIFT_INVARIANT(sift_derived_list_matches_plan(src, &b->pa->plan, b->ncols), "a copied lookup record has the cubes of the build");
	note_writer(b, slot, LOOKUP_WRITER_COPY, src, g);
	if (sift_derived_list_granule_dependent(src, g))
		mark_dependent(b, slot);
	if (b->deps_writer != NULL)
	{
		sift_deps_writer_copy_slot(b->deps_writer, slot, src, g, b->cache, b->spec_sig, &b->rdep, recompute_routes);
		if (recompute_routes)
			MemoryContextReset(b->cache->scratch_cx);
	}
	if (slot == 0 && b->raw_cube == NULL && src->has_raw_cube && b->raw_plan != NULL)
		b->raw_cube = sift_lookup_raw_begin(b->cx, b->raw_plan, &b->h, b->raw_ng, b->raw_cap, true);
	if (b->raw_cube != NULL)
		(void) sift_lookup_raw_copy_granule(b->raw_cube, src, g, slot, gd);
	return !b->skip && sift_preagg_v2_copy_granule(b->pa, src->source, src->preagg, section, g, slot, gd, copy_key, &copy);
}

static void
commit_granule_refs(SiftDerivedListBuild *b, uint32 g, LookupRefs *refs, bool *dependent)
{
	if (b->deps_writer == NULL)
		return;
	if (refs->seen == NULL || !refs->complete)
	{
		if (*dependent)
			sift_deps_writer_mark_candidate(b->deps_writer, g);
		return;
	}
	if (refs->gran_refs.len == 0)
		*dependent = false;
	else
	{
		SiftDerivedGranDeps deps_hdr;

		(void) sift_gran_deps_finish(&refs->deps, &deps_hdr);
		*dependent = true;
		sift_deps_writer_add(b->deps_writer, g, &deps_hdr, refs->deps.fks, refs->deps.maps,
							 refs->gran_refs.data, (uint32) refs->gran_refs.len);
	}
}

typedef struct RemapRefCtx { SiftDerivedListBuild *b; LookupRefs *refs; } RemapRefCtx;

static bool
remap_intern_cb(void *arg, int out_idx, const char *p, uint32 len, uint32 hash, uint32 *code_out)
{
	return dict_intern((SiftDerivedListBuild *) arg, out_idx, p, len, hash, code_out);
}

static void
remap_note_ref_cb(void *arg, uint32 slot, int64 fk,
				  const char *p0, uint32 len0, const char *p1, uint32 len1, const char *p2, uint32 len2,
				  const char *o0, uint32 olen0, const char *o1, uint32 olen1)
{
	RemapRefCtx *c = (RemapRefCtx *) arg;
	MemoryContext old = MemoryContextSwitchTo(c->b->granule);
	SiftDerivedLookupKey key = {.p = {p0, p1, p2}, .len = {len0, len1, len2}};
	SiftDerivedLookupEntry ent = {0};
	SiftDerivedStr *s0 = NULL, *s1 = NULL;

	if (o0 != NULL) { s0 = palloc(sift_derived_str_size(olen0)); s0->len = olen0; memcpy(s0->data, o0, olen0); s0->data[olen0] = '\0'; ent.out[0] = s0; }
	if (o1 != NULL) { s1 = palloc(sift_derived_str_size(olen1)); s1->len = olen1; memcpy(s1->data, o1, olen1); s1->data[olen1] = '\0'; ent.out[1] = s1; }
	if (c->refs->complete)
		remember_ref(c->b, slot, c->refs, fk, &key, (s0 != NULL || s1 != NULL) ? &ent : NULL);
	MemoryContextSwitchTo(old);
}

bool
sift_derived_list_remap_granule(SiftDerivedListBuild *b, const SiftDerivedListPart *src,
								uint32 g, uint32 slot, const SiftGranuleDesc *gd)
{
	MemoryContext old;
	LookupRefs	refs = {0};
	RemapRefCtx rctx;
	bool		dependent = false;
	bool		ok;

	if (!b || b->skip || !b->pa || !src || !src->has_raw_cube)
		return false;
	note_writer(b, slot, LOOKUP_WRITER_REMAP, src, g);
	if (slot == 0 && b->raw_cube == NULL && b->raw_plan != NULL)
		b->raw_cube = sift_lookup_raw_begin(b->cx, b->raw_plan, &b->h, b->raw_ng, b->raw_cap, true);
	old = MemoryContextSwitchTo(b->granule);
	if (b->deps_writer != NULL)
		refs = (LookupRefs) {.seen = dict_hash_create(b->granule), .complete = true};
	rctx = (RemapRefCtx) {.b = b, .refs = &refs};
	ok = sift_lookup_raw_remap_granule(b->pa, b->raw_cube, src, g, slot, gd, b->cache,
									   remap_intern_cb, b,
									   refs.seen != NULL ? remap_note_ref_cb : NULL, &rctx, &dependent);
	if (ok)
	{
		commit_granule_refs(b, slot, &refs, &dependent);
		if (dependent)
			mark_dependent(b, slot);
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(b->granule);
	MemoryContextReset(b->cache->scratch_cx);
	return ok;
}

void
sift_derived_list_skip_granule(SiftDerivedListBuild *b, uint32 g)
{
	if (b->pa != NULL)
		sift_preagg_v2_skip_granule(b->pa, g);
	if (b->raw_cube != NULL)
		sift_lookup_raw_skip_granule(b->raw_cube, g);
}

bool
sift_derived_list_add(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 bytes, const bool *selected)
{
	MemoryContext old;
	SiftColIn  *all;
	const SiftDictEnc **adict;
	int			n;
	const SiftListLookupResolved *r;
	bool		dependent = false;
	bool		derived;
	bool complete = false;
	LookupRefs refs = {0};

	if (!b || b->skip)
		return false;
	note_writer(b, g, LOOKUP_WRITER_ADD, NULL, g);
	if (!derive_granule_ok(b, cols, nrows, selected))
	{
		sift_lookup_raw_abort(b->raw_cube);
		sift_derived_list_skip_granule(b, g);
		return false;
	}
	r = &b->cache->r;
	n = b->ncols + b->h.n_out;
	old = MemoryContextSwitchTo(b->granule);
	all = palloc_array(SiftColIn, n);
	adict = palloc0_array(const SiftDictEnc *, n);
	memcpy(all, cols, b->ncols * sizeof(*all));
	if (dicts)
		memcpy(adict, dicts, b->ncols * sizeof(*adict));
	if (b->deps_writer != NULL)
		refs = (LookupRefs) {.seen = dict_hash_create(b->granule),.complete = true};
	derived = derive(b, g, cols, adict, nrows, selected, all + b->ncols, &dependent, &refs);
	MemoryContextReset(b->cache->scratch_cx);
	if (derived)
		commit_granule_refs(b, g, &refs, &dependent);
	else if (b->deps_writer != NULL)
		sift_deps_writer_mark_candidate(b->deps_writer, g);
	if (dependent || !derived)
		mark_dependent(b, g);
	if (!derived)
	{
		b->skip |= !b->explicit_plan;
		sift_lookup_raw_abort(b->raw_cube);
		sift_derived_list_skip_granule(b, g);
		MemoryContextSwitchTo(old);
		MemoryContextReset(b->granule);
		return false;
	}
	if (!b->skip && !b->pa)
	{
		SiftPreaggPlan plan = {0};
		SiftRows	rows = {.ncols = n,.nrows = nrows,.cols = all,.preagg_decl = b->decl};
		int			month = -1;

		for (int c = 0; c < b->ncols; c++)
			if (b->schema->cols[c].type == SIFT_COLT_DATE && cols[c].group1 == 0)
			{
				month = c;
				break;
			}
		if (sift_pag_plan_derived(&rows, adict, &plan, r->fk, month, b->h.n_out, r->raw, b->row_card))
		{
			MemoryContextSwitchTo(b->cx);
			b->budget.slack = DERIVED_ROW_SLACK;
			b->pa = sift_preagg_v2_begin(&plan, 1, &b->budget);
			MemoryContextSwitchTo(b->granule);
		}
	}
	if (b->pa && !b->skip)
	{
		const uint32 *off = cols[r->group].eoff;
		const uint64 gbytes = Max(bytes, (uint64) (off[nrows] - off[0]) * DERIVED_ELEMENT_BYTES);

		b->base_bytes += bytes;
		sift_preagg_v2_grow(b->pa, g + 1);
		complete = sift_preagg_v2_add_selected(b->pa, g, all, nrows, adict, selected, gbytes);
		if (b->raw_cube != NULL)
		{
			if (complete)
			{
				(void) sift_lookup_raw_add(b->raw_cube, g, cols, adict, nrows, selected, gbytes);
				if (sift_lookup_raw_used(b->raw_cube) > Max(b->base_bytes * 2, UINT64_C(256) << 10))
					sift_lookup_raw_abort(b->raw_cube);
			}
			else
				sift_lookup_raw_abort(b->raw_cube);
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(b->granule);
	return complete;
}

static int
cell_cmp(const void *a, const void *b)
{
	const SiftPreaggGroupHdr *x = a,
			   *y = b;

	if (x->dim_null_mask != y->dim_null_mask)
		return x->dim_null_mask < y->dim_null_mask ? -1 : 1;
	for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
		if (x->keys[d] != y->keys[d])
			return x->keys[d] < y->keys[d] ? -1 : 1;
	return 0;
}

static const char *
uninterned_cell(const SiftDerivedListBuild *b, uint32 ng, int c, int d, uint32 cell, int i)
{
	static const char *const paths[] = {"no", "add", "copy", "remap"};
	const uint32 *dir = b->pa->first[c];
	const int64 key = ((const SiftPreaggGroupHdr *) (b->pa->cells[c].data + (uint64) cell * sift_pag_cell_size(&b->pa->plan.cube[c])))->keys[d];
	uint32		lo = 0,
				hi = ng;
	LookupSlotWriter w = {0};

	while (hi - lo > 1)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (dir[mid] <= cell)
			lo = mid;
		else
			hi = mid;
	}
	if (lo < b->nwriters)
		w = b->writers[lo];
	return psprintf("the %s writer of slot %u (%s) left key " INT64_FORMAT " in cube %d dimension %d, past the " UINT64_FORMAT " codes of dictionary %d",
					paths[w.path], lo, w.path == LOOKUP_WRITER_COPY || w.path == LOOKUP_WRITER_REMAP ?
					psprintf("source record part " UINT64_FORMAT " granule %u", w.src_part_gen, w.src_granule) : "base rows",
					key, c, d, (uint64) (b->dict_entries[i].len / sizeof(SiftLookupDictEntry *)), i);
}

static void
virtualize(SiftDerivedListBuild *b, uint32 ng, uint32 **rank)
{
	SiftPreaggBuild *pa = b->pa;

	sift_preagg_v2_grow(pa, ng);
	for (int c = 0; c < pa->plan.ncubes; c++)
	{
		SiftPreaggCubeDesc *cd = &pa->plan.cube[c];
		const uint32 *dir = pa->first[c];
		uint32		cell = sift_pag_cell_size(cd);
		char	   *cells = pa->cells[c].data;

		SIFT_INVARIANT(dir[0] == 0, "lookup granule directory begins at zero");
		for (int d = 0; d < cd->ndims; d++)
		{
			int			i = cd->dim_leaf[d] - b->ncols;

			if (i < 0)
				continue;
			cd->dim_leaf[d] = SIFT_DERIVED_LEAF(i);
			for (uint32 k = 0; k < dir[ng]; k++)
			{
				SiftPreaggGroupHdr *gh = (SiftPreaggGroupHdr *) (cells + (uint64) k * cell);

				if (!(gh->dim_null_mask & (1 << d)))
				{
					SIFT_INVARIANT((uint64) gh->keys[d] < b->dict_entries[i].len / sizeof(SiftLookupDictEntry *),
								   "lookup cell dictionary code was interned: %s", uninterned_cell(b, ng, c, d, k, i));
					gh->keys[d] = rank[i][gh->keys[d]];
				}
			}
		}
		for (uint32 g = 0; g < ng; g++)
		{
			/* check-complexity: allow qsort-in-loop: each granule is a separate run of at most 8192 cells */
			qsort(cells + (uint64) dir[g] * cell, dir[g + 1] - dir[g], cell, cell_cmp);
		}
	}
}

static void
close_build(SiftDerivedListBuild *b, LOCKMODE lock)
{
	if (!b) return;
	if (b->deps_writer != NULL) sift_deps_writer_close(b->deps_writer);
	if (b->owns_cache) sift_derived_cache_close(b->cache, lock);
	MemoryContextDelete(b->cx);
}

void sift_derived_list_abort(SiftDerivedListBuild *b) { close_build(b, AccessShareLock); }

void
sift_derived_list_set_deps_out(SiftDerivedListBuild *b, SiftSecInput *deps_sec, SiftSecInput *raw_sec, bool *deps_has_refs)
{
	if (b != NULL) { b->deps_sec_out = deps_sec; b->raw_sec_out = raw_sec; b->deps_has_refs_out = deps_has_refs; }
}

void *
sift_derived_list_finish(SiftDerivedListBuild *b, uint32 ng, const SiftDictEnc *const *images, uint64 *len)
{
	SiftPartBuf out = {0};
	SiftSecInput *deps_sec = b ? b->deps_sec_out : NULL;
	SiftSecInput *raw_sec = b ? b->raw_sec_out : NULL;
	bool	   *deps_has_refs = b ? b->deps_has_refs_out : NULL;

	if (deps_sec != NULL) *deps_sec = (SiftSecInput) {0};
	if (raw_sec != NULL) *raw_sec = (SiftSecInput) {0};
	if (deps_has_refs != NULL) *deps_has_refs = false;
	if (!b) return NULL;
	if (!b->skip && b->pa && ng > 0 && (images == NULL || sift_preagg_v2_remap_images(b->pa, ng, images)))
	{
		SiftDerivedListHdr *h = &b->h;
		uint32	   *rank[2];
		uint64		pa_len = 0;
		void	   *pa;
		const bool	emit_deps_v2 = deps_sec != NULL && b->deps_writer != NULL;

		sift_part_buf_append(&out, h, sizeof(*h));
		if (b->cache->r.where)
		{
			h->where_str_off = out.len;
			h->where_str_len = strlen(b->cache->r.where);
			sift_part_buf_append(&out, b->cache->r.where, h->where_str_len);
		}
		for (int i = 0; i < h->n_out; i++)
		{
			sift_part_buf_pad8(&out);
			h->dict_off[i] = out.len;
			rank[i] = sift_lookup_dict_write(&b->dict_entries[i], &out);
			h->dict_len[i] = out.len - h->dict_off[i];
		}
		virtualize(b, ng, rank);
#ifdef SIFT_TESTING
		if (sift_test_lookup_reverse_dims && b->explicit_plan)
			sift_test_lookup_reverse_cubes(b->pa, ng);
#endif
		pa = sift_preagg_v2_finish_ng(b->pa, ng, &pa_len);
		if (pa)
		{
			sift_part_buf_pad8(&out);
			if (emit_deps_v2)
			{
				sift_deps_writer_finish(b->deps_writer, ng, &b->rdep, deps_sec, deps_has_refs);
				b->deps_writer = NULL;
			}
			if (raw_sec != NULL && b->raw_cube != NULL)
			{
				uint64		rlen = 0;
				void	   *rdata = sift_lookup_raw_finish(b->raw_cube, ng, images, &rlen);

				if (rdata != NULL)
				{
					const uint64 raw_limit = Max(pa_len, UINT64_C(64) << 10);

					if (b->base_bytes > 0 && rlen > Max(b->base_bytes * 2, UINT64_C(64) << 10))
						pfree(rdata);
					else if (rlen > raw_limit)
						pfree(rdata);
					else
						*raw_sec = (SiftSecInput) {.tag = SEC_LOOKUP_RAW_CUBE, .data = rdata, .len = rlen};
				}
			}
			if (b->dependent != NULL && b->ndependent > 0 && b->ndependent < ng)
			{
				sift_part_buf_append(&out, b->dependent, sift_derived_list_dependency_bytes(ng));
				sift_part_buf_pad8(&out);
			}
			h->preagg_off = out.len; h->preagg_len = pa_len;
			sift_part_buf_append(&out, pa, pa_len);
			memcpy(out.data, h, sizeof(*h));
			for (int i = 0; i < h->n_out; i++) pfree(rank[i]);
			pfree(pa);
		}
	}
	if (out.data) b->cache->published = true;
	close_build(b, out.data ? NoLock : AccessShareLock);
	*len = out.len;
	return out.data;
}
