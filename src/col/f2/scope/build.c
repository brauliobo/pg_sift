/*
 * col/f2/scope/build.c - the build and the refresh of the summaries of a scope (f2_scope.h), for an index and for a sift_table: the part each summary is kept in, the build over the entity parts of the
 * manifest, the refresh of the ones that are not what the parts and the pairs are now, and the blocks of a summary.
 */
#include "postgres.h"

#include "storage/buffile.h"

#include "port/pg_crc32c.h"

#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "commands/vacuum.h"
#include "utils/snapmgr.h"

#include "col/f2/scope/scope.h"
#include "col/f2/part/vis.h"
#include "col/scope/scope.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/gate.h"
#include "core/maint/pace.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/map_meas.h"

/* The relation this backend wrote summaries of that no commit names yet: an abort leaves them to the orphan sweep, which it asks for */
static RelFileLocator unnamed;

static void
unnamed_abort(void)
{
	if (RelFileNumberIsValid(unnamed.relNumber))
		sift_fsm_note_orphans(&unnamed);
	unnamed.relNumber = InvalidRelFileNumber;
}

static void
unnamed_xact_end(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_ABORT)
		unnamed_abort();
	unnamed.relNumber = InvalidRelFileNumber;
}

static void
unnamed_subxact_end(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg)
{
	if (event == SUBXACT_EVENT_ABORT_SUB)
		unnamed_abort();
}

static void
unnamed_written(Relation rel)
{
	static bool registered;

	if (!registered)
	{
		sift_xact_callback(unnamed_xact_end, NULL);
		sift_subxact_callback(unnamed_subxact_end, NULL);
		registered = true;
	}
	sift_xact_touch();
	unnamed = rel->rd_locator;
}

/* The part a summary is kept in: one section, the object */
static SiftManifestScopeRef
write_summary(Relation rel, int ord, const SiftSecInput *sec, uint64 gen, uint32 nkeys)
{
	SiftPartIn	in = {.part_id = 0,.part_gen = gen,.level = 0,.ncols = 0,.flags = SIFT_PART_FLAG_SCOPE,.nrows = nkeys,.ngranules = 0,.granule_rows = SIFT_GRANULE_ROWS,
	.min_xid = sift_xid_to_fxid(FrozenTransactionId),.max_xid = sift_xid_to_fxid(FrozenTransactionId),.sections = sec,.nsections = 1,.inline_extent_cap = -1,.bulk_tail = true};
	SiftPartDesc d;

	unnamed_written(rel);
	d = sift_part_write(rel, &in);
	return (SiftManifestScopeRef) {.scope_ord = ord,.flags = SIFT_SCOPEREF_ACTIVE,.header_blk = d.header_blk,.meta_gen = gen};
}

typedef struct ScopeObjectOutput
{
	StringInfoData bytes;
	BufFile    *file;
	uint64		limit;
} ScopeObjectOutput;

static void
object_append(void *arg, const void *bytes, uint64 len)
{
	ScopeObjectOutput *obj = arg;

	if (obj->file == NULL && (len > obj->limit || (uint64) obj->bytes.len > obj->limit - len))
	{
		obj->file = BufFileCreateTemp(false);
		BufFileWrite(obj->file, obj->bytes.data, obj->bytes.len);
		pfree(obj->bytes.data);
		obj->bytes = (StringInfoData) {0};
	}
	if (obj->file != NULL)
		BufFileWrite(obj->file, bytes, len);
	else
		appendBinaryStringInfo(&obj->bytes, bytes, len);
}

static void
object_read(void *arg, uint64 off, uint64 len, void *dst)
{
	ScopeObjectOutput *obj = arg;

	if (obj->file != NULL)
		sift_f2_scope_file_read(obj->file, off, len, dst);
	else
		memcpy(dst, obj->bytes.data + off, len);
}

static void
object_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	ScopeObjectOutput *obj = arg;

	if (obj->file != NULL)
	{
		if (BufFileSeek(obj->file, 0, off, SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in scope summary file: %m")));
		BufFileWrite(obj->file, bytes, (Size) n);
	}
	else
		memcpy(obj->bytes.data + off, bytes, n);
}

static uint64
object_inline_limit(void)
{
	return sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1));
}

static SiftManifestScopeRef
write_object(Relation rel, int ord, ScopeObjectOutput *obj, uint64 len, uint64 gen, uint32 nkeys,
			 ScopeChunkReader *old_ctree, const bool *chunk_dirty)
{
	SiftSecInput section = {.tag = SEC_SCOPE_HDR,.flags = SIFT_SEC_FLAG_REQUIRED};
	ScopeObjectOutput packed = {.limit = obj->limit};
	SiftScopeSection raw = obj->file != NULL
		? (SiftScopeSection) {.len = len, .read = object_read, .arg = obj}
		: (SiftScopeSection) {.p = obj->bytes.data, .len = (uint64) obj->bytes.len};
	SiftScopeWrite pw = {.append = object_append, .arg = &packed, .read = object_read, .write_at = object_write_at};
	SiftManifestScopeRef ref;

	initStringInfo(&packed.bytes);
	sift_scope_ctree_pack(&raw, &pw, old_ctree, chunk_dirty);
	if (obj->file != NULL)
		BufFileClose(obj->file);
	else
		pfree(obj->bytes.data);
	if (packed.file != NULL)
	{
		section.len = pw.len;
		section.fill = sift_f2_scope_file_read;
		section.fill_arg = packed.file;
	}
	else
	{
		section.data = packed.bytes.data;
		section.len = packed.bytes.len;
	}
	ref = write_summary(rel, ord, &section, gen, nkeys);
	if (packed.file != NULL)
		BufFileClose(packed.file);
	else
		pfree(packed.bytes.data);
	return ref;
}

static void
build_stamps(Relation rel, int ord, const SiftScopeSpec *sp, Snapshot snap, SiftScopeBuildSpec *spec)
{
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS] = {0};

	StaticAssertStmt(sizeof(SiftConnStamp) <= sizeof(SiftScopeStampImage), "a journal stamp fits the image the summary keeps");
	if (sift_scope_take(rel, ord, snap, stamp) != SIFT_CONN_OK)
		for (int j = 0; j < sift_scope_njournals(sp); j++)
			stamp[j] = (SiftConnStamp) {.xmin = snap->xmin};
	for (int j = 0; j < sift_scope_njournals(sp); j++)
		memcpy(&spec->stamps[j], &stamp[j], sizeof(SiftConnStamp));
}

static void
spec_init(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, Snapshot snap, uint64 gen, SiftScopeBuildSpec *spec)
{
	*spec = (SiftScopeBuildSpec) {.shape = sc->shape,.map_meas = sc->map_meas,.scope_ord = sc->ord,.member_leaf = sc->member_leaf,.time_leaf = sc->time_leaf,.ntopk_rings = sc->nrings,
	.schema_hash = store->schema->hash,.mem_budget = Max((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1), (uint64) sift_limit(scope_build_mem_min, SIFT_SCOPE_BUILD_MEM_MIN)),.meta_epoch = gen};
	memset(spec->extra_leaf, 0xFF, sizeof(spec->extra_leaf));
	for (int q = 1; q < sc->nrings; q++)
		spec->extra_leaf[q - 1] = (int16) sc->ring_leaf[q - 1];
	for (int d = 0; d < sc->shape.ndims; d++)
		spec->dim_desc[d] = (SiftScopeDimDesc) {.leaf = (int16) sc->dim_leaf[d], .kind = SIFT_SDIM_INT};
	build_stamps(rel, sc->ord, sc->spec, snap, spec);
	if (sc->time_leaf >= 0)
		spec->flags |= SIFT_SMETA_ENTITY_MONTH;
	if (sift_scope_pairs_multiset(rel, sc->spec))
		spec->flags |= SIFT_SMETA_MULTISET;
}

static bool
is_key_order_leaf(const SiftF2Store *store, int leaf)
{
	for (int k = 0; k < store->nkey; k++)
		if (store->key_cols[k] == leaf)
			return true;
	return false;
}

/* Auto-detect sparse exclusion column (>= 90% NULLs) for Dual Live + Excluded summary */
static int16
detect_dual_excl_leaf(SiftF2ScopeParts *p, const SiftF2Store *store, const SiftF2ScopeCfg *cfg)
{
	int16		best = -1;
	uint64		best_nonnull = UINT64_MAX;

	for (int i = 0; i < store->ncols; i++)
	{
		const SiftColDef *d = &store->schema->cols[i];
		SiftF2LeafShape sh;
		uint64		nonnull;
		bool		is_ts;

		if (i == cfg->member_leaf || i == cfg->time_leaf || is_key_order_leaf(store, i) ||
			!sift_f2s_kept(store, cfg->spec, i) || !sift_f2s_plain_leaf(d) || d->store != SIFT_COLS_INT)
			continue;
		is_ts = d->type == SIFT_COLT_TIMESTAMPTZ || d->type == SIFT_COLT_TIMESTAMP || d->type == SIFT_COLT_DATE;
		if (!is_ts && d->type != SIFT_COLT_BOOL)
			continue;
		if (!sift_f2s_leaf_direct(p, i))
			continue;
		sift_f2s_leaf_shape(p, i, &sh);
		if (sh.nrows == 0 || sh.nnull == 0)
			continue;
		nonnull = sh.nrows - sh.nnull;
		if (!is_ts && nonnull == 0)
			continue;
		if (nonnull * 100 <= sh.nrows * 10 && (best < 0 || nonnull < best_nonnull))
		{
			best_nonnull = nonnull;
			best = (int16) i;
		}
	}
	return best;
}

/* The order leaves of the rings: the ones of the leaves of the relation that the zones of the parts say are set in enough rows; an integer column only when its zones rise, as a key or a sequence does, not a hash or a measure */
static void
pick_rings(SiftF2ScopeParts *p, SiftF2ScopeCfg *cfg, const SiftF2Store *store, SiftScopeBuildSpec *spec)
{
	SiftScopeRingCand *cand = palloc(Max(store->ncols, 1) * sizeof(SiftScopeRingCand));
	uint32		n = 0;

	if (cfg->time_leaf < 0)
		return;
	for (int i = 0; i < store->ncols; i++)
	{
		const int	kind = sift_f2s_ring_kind(&store->schema->cols[i]);
		SiftScopeRingCand c = {.leaf = (int16) i,.kind = (uint8) kind};
		SiftF2LeafShape sh;

		if (kind == 0 || i == cfg->member_leaf || i == cfg->time_leaf || !sift_f2s_kept(store, cfg->spec, i) || !sift_f2s_leaf_direct(p, i))
			continue;
		sift_f2s_leaf_shape(p, i, &sh);
		if (kind == SIFT_RING_KIND_ORDINAL && sh.nrise * 100 < sh.nzones * SIFT_SCOPE_RING_RISING_PCT)
			continue;
		c.nrows = sh.nrows;
		c.nnull = sh.nnull;
		cand[n++] = c;
	}
	cfg->nrings = (int) sift_scope_rings_pick(spec, cand, n);
	for (int q = 1; q < cfg->nrings; q++)
	{
		cfg->ring_leaf[q - 1] = spec->extra_leaf[q - 1];
		cfg->ring_unit[q - 1] = store->schema->cols[cfg->ring_leaf[q - 1]].type == SIFT_COLT_DATE ? USECS_PER_DAY : 1;
	}
	pfree(cand);
}

#define CLUSTER_SAMPLE_GRANULES	16

static uint32
distinct_homes(const SiftEntHome *runs, uint32 n)
{
	int64	   *h = palloc(Max(n, 1) * sizeof(int64));
	uint32		u = 0;

	for (uint32 i = 0; i < n; i++)
		h[i] = runs[i].home;
	qsort(h, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
		u += i == 0 || h[i] != h[i - 1];
	pfree(h);
	return u;
}

/* STOR[STOR-SCOPE-03]: entity route kept only if granules are clustered (<= max 2 or keys/8 homes) */
static uint32
physical_clustering(SiftF2ScopeParts *p, const SiftScopePairMap *pm)
{
	const uint32 want = sift_spm_cluster_auto(pm);
	const SiftScopeGranSource src = sift_f2s_source(p);
	SiftEntHome *runs;
	uint32		total = 0,
				sampled = 0;
	uint64		homes = 0;

	for (int i = 0; want != 0 && i < p->n; i++)
		total += p->s[i].ng;
	if (want == 0 || total == 0)
		return 0;
	runs = palloc(sizeof(*runs) << SIFT_GRANULE_ROW_BITS);
	for (uint32 g = 0; g < total; g += Max(total / CLUSTER_SAMPLE_GRANULES, 1), sampled++)
		homes += distinct_homes(runs, src.runs(src.arg, g, runs));
	pfree(runs);
	return homes <= (uint64) sampled * Max(2, pm->nkeys / 8) ? want : 0;
}

/* A summary of a table is built over parts whose leaves of the cubes read as the table's own and no column delta of which patches what the summary reads: of an index always */
static bool
buildable(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap)
{
	SiftF2ScopeParts *p;
	bool		ok;

	if (!sift_f2s_is_table(store))
		return true;
	p = sift_f2s_parts_new(rel, store, heap, cfg, snap, NULL, sift_f2s_parts_in_manifest(mr));
	sift_f2s_parts_of_manifest(p, mr);
	ok = sift_f2s_parts_exact(p) && sift_f2s_deltas_clear(rel, store, cfg->ord, mr);
	MemoryContextDelete(p->gcx);
	return ok;
}

static SiftManifestScopeRef
build_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	SiftF2ScopeCfg cfg = *base;
	SiftScopeMapMeasures maps = {0};
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	SiftF2ScopeParts *p;
	SiftScopeBuild *b;
	SiftScopeGranSource src;
	ScopeObjectOutput out = {.limit = object_inline_limit()};
	SiftScopeWrite output = {.append = object_append, .arg = &out};
	uint64		gen = sift_manifest_new_gen(rel, 1);
	SiftManifestScopeRef ref;
	int16		excl_leaf;

	cfg.nrings = cfg.time_leaf >= 0 ? 1 : 0;
	cfg.mem = sift_f2s_mem_open(heap, rel, store, &cfg, true);
	pm = sift_f2s_build_pairs(heap, rel, &cfg, snap, sift_f2s_key_map(heap, rel, cfg.spec, true));
	cfg.mem = sift_f2s_mem_open(heap, rel, store, &cfg, false);
	p = sift_f2s_parts_new(rel, store, heap, &cfg, snap, pm, sift_f2s_parts_in_manifest(mr));
	sift_f2s_parts_of_manifest(p, mr);
	sift_f2s_maps_infer(p, &cfg, &maps);
	spec_init(rel, store, &cfg, snap, gen, &spec);
	spec.flags |= cfg.mem != NULL ? SIFT_SMETA_CODED_MEM : 0;
	pick_rings(p, &cfg, store, &spec);
	spec.flags |= physical_clustering(p, pm);
	excl_leaf = detect_dual_excl_leaf(p, store, &cfg);
	if (excl_leaf >= 0)
	{
		spec.flags |= SIFT_SMETA_DUAL_EXCL;
		spec.null_filter_leaf = excl_leaf;
		p->excl_leaf = excl_leaf;
	}
	spec.nrows = 0;
	for (int i = 0; i < p->n; i++)
		spec.nrows += p->s[i].d.nrows;
	initStringInfo(&out.bytes);
	spec.output = &output;
	b = sift_scope_build_begin(&spec, pm);
	for (int i = 0; i < p->n; i++)
		(void) sift_scope_build_add_part(b, p->s[i].part_gen, p->s[i].ng);
	src = sift_f2s_source(p);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, &out.bytes, NULL);
	ref = write_object(rel, cfg.ord, &out, output.len, gen, pm->nkeys, NULL, NULL);
	sift_spm_free(pm);
	MemoryContextDelete(p->gcx);
	return ref;
}

typedef SiftManifestScopeRef (*ScopeBuilder) (Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap);

/* What one summary takes to build (the parts it opens, the pairs, the object) lives in a context of its own, the reference to the part it wrote is all that stays */
static SiftManifestScopeRef
build_scratch(ScopeBuilder one, Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope summary"),
				old = MemoryContextSwitchTo(cx);
	SiftManifestScopeRef ref = one(heap, rel, store, base, mr, snap);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return ref;
}

/* The active summary of each scope ord below nscope (flags 0 for one that has none) */
static SiftManifestScopeRef *
current_refs(Relation rel, int nscope)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *old = sift_manifest_read_scopes(rel, &meta, &n);
	SiftManifestScopeRef *cur = palloc0(Max(nscope, 1) * sizeof(SiftManifestScopeRef));

	for (int i = 0; i < n; i++)
		if (old[i].scope_ord < nscope && (old[i].flags & SIFT_SCOPEREF_ACTIVE))
			cur[old[i].scope_ord] = old[i];
	return cur;
}

/* The extents of the summaries the directory names now and the replaced ones hold: released by the commit that names their successors */
static SiftExtent *
replaced_extents(Relation rel, const SiftManifestScopeRef *refs, int nrefs, int *nrel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			nold;
	SiftManifestScopeRef *old = sift_manifest_read_scopes(rel, &meta, &nold);
	SiftExtent *release = NULL;

	*nrel = 0;
	for (int i = 0, j = 0; i < nold && j < nrefs; i++)
	{
		const SiftManifestScopeRef *prev = &old[i];
		int			nb;
		SiftExtent *ext;

		while (j < nrefs && refs[j].scope_ord < prev->scope_ord)
			j++;
		if (j == nrefs || refs[j].scope_ord != prev->scope_ord || !(prev->flags & SIFT_SCOPEREF_ACTIVE))
			continue;
		ext = sift_part_blocks(sift_part_open(rel, prev->header_blk, prev->meta_gen, 0), &nb);
		release = release ? repalloc(release, (*nrel + nb) * sizeof(SiftExtent)) : palloc(nb * sizeof(SiftExtent));
		memcpy(release + *nrel, ext, nb * sizeof(SiftExtent));
		*nrel += nb;
	}
	return release;
}

/* Publish the new summaries in scope order and release the blocks of the active summaries they replace in the same commit */
static void
commit_scopes(Relation rel, const SiftManifestRead *mr, SiftManifestScopeRef *refs, int nrefs)
{
	int			nrel;
	SiftExtent *release;

	if (nrefs == 0)
		return;
	release = replaced_extents(rel, refs, nrefs, &nrel);
	SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);
	sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = mr->entries[0].part_id,.key_lo = mr->entries[0].key_lo,.update_scopes = refs,.nupdate_scopes = nrefs,
	.release = release,.nrelease = nrel});
	unnamed.relNumber = InvalidRelFileNumber;
}

void
sift_f2_scope_build(Relation heap, Relation rel)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const int	nscope = sift_f2s_nscopes(store);
	SiftManifestRead mr = sift_f2_settled_manifest(rel, &store->spec);
	Snapshot	snap = RegisterSnapshot(GetLatestSnapshot());
	SiftManifestScopeRef *refs = palloc(nscope * sizeof(SiftManifestScopeRef));
	int			nrefs = 0;

	for (int s = 0; s < nscope; s++)
	{
		SiftF2ScopeCfg sc;

		if (!sift_f2s_supported(rel, store, s))
			continue;
		sift_f2s_cfg(rel, store, s, &sc);
		refs[nrefs++] = build_scratch(build_one, heap, rel, store, &sc, &mr, snap);
	}
	commit_scopes(rel, &mr, refs, nrefs);
	UnregisterSnapshot(snap);
}

SiftF2ScopeRefreshes sift_f2_scope_refreshes;

typedef struct PartDiff
{
	uint64	   *retired;
	uint32		nretired;
	SiftScopeNewPart *added;
	uint32		nadded;
	uint64		added_rows;
	uint64		kept_rows;
} PartDiff;

/* A summary that lacks only a tenth of the rows or less waits: writing it again costs its whole size, and the next flush may bring the rest */
#define SIFT_SCOPE_GROWTH_PCT	10

/* The granules and the rows of a part, read from its header in a context that goes at once: the parts of a relation are not kept open together */
static void
part_shape(Relation rel, const SiftPartDesc *d, uint32 part_id, uint32 *ngranules, uint64 *nrows)
{
	*ngranules = d->ngranules;
	*nrows = d->nrows;
	if (*ngranules != 0 || *nrows == 0)
		return;
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift scope part shape");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	const SiftPart *part = sift_part_open_desc(rel, d, part_id);

	*ngranules = part->hdr.ngranules;
	*nrows = part->hdr.nrows;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
}

static void
diff_parts(Relation rel, const SiftScopeMeta *old, const SiftManifestRead *mr, PartDiff *d)
{
	uint32		nman = (uint32) sift_f2s_parts_in_manifest(mr);
	bool	   *seen = palloc0(Max(old->hdr.nparts, 1));
	SiftGenMap	named;

	sift_f2s_meta_map(old, &named);
	*d = (PartDiff) {.retired = palloc(Max(old->hdr.nparts, 1) * sizeof(uint64)),.added = palloc(Max(nman, 1) * sizeof(SiftScopeNewPart))};
	for (int k = 0; k < mr->n; k++)
	{
		int			np;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr->entries[k], &np);

		for (int j = 0; j < np; j++)
		{
			uint32		ngranules,
						at;
			uint64		nrows;

			part_shape(rel, &parts[j], (uint32) mr->entries[k].part_id, &ngranules, &nrows);
			if (ngranules == 0)
				continue;
			if (!sift_f2s_gen_map_find(&named, parts[j].part_gen, &at))
			{
				d->added[d->nadded++] = (SiftScopeNewPart) {parts[j].part_gen, ngranules};
				d->added_rows += nrows;
			}
			else
			{
				seen[at] = true;
				d->kept_rows += nrows;
			}
		}
		pfree(parts);
	}
	for (uint32 e = 0; e < old->hdr.nparts; e++)
		{
			uint64		gen = sift_scope_part_at(old, e, &(SiftScopePartMapEntry) {0})->part_gen;

			if (gen != 0 && !seen[e])
				d->retired[d->nretired++] = gen;
		}
	pfree(seen);
}

static int
slot_by_base(const void *a, const void *b)
{
	const SiftF2ScopeSlot *x = a,
			   *y = b;

	return x->base < y->base ? -1 : x->base > y->base;
}

/* The parts of the manifest where the summary numbers their granules: the ones it names at their bases, the new ones after its last */
static SiftF2ScopeParts *
refresh_parts(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, Snapshot snap, SiftScopePairMap *pm, const SiftManifestRead *mr, const SiftScopeMeta *old)
{
	SiftF2ScopeParts *p = sift_f2s_parts_new(rel, store, heap, cfg, snap, pm, sift_f2s_parts_in_manifest(mr));
	uint32		next = (uint32) old->hdr.total_granules;
	SiftGenMap	named;

	sift_f2s_meta_map(old, &named);
	for (int k = 0; k < mr->n; k++)
	{
		int			np;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr->entries[k], &np);

		for (int j = 0; j < np; j++)
		{
			uint32		base = next,
						ngranules,
						at;
			uint64		nrows;

			part_shape(rel, &parts[j], (uint32) mr->entries[k].part_id, &ngranules, &nrows);
			if (ngranules == 0)
				continue;
			if (sift_f2s_gen_map_find(&named, parts[j].part_gen, &at))
				base = sift_scope_part_at(old, at, &(SiftScopePartMapEntry) {0})->base_granule_idx;
			next += base == next ? ngranules : 0;
			(void) sift_f2s_parts_add(p, &parts[j], mr->entries[k].part_id, base, ngranules);
		}
		pfree(parts);
	}
	qsort(p->s, p->n, sizeof(SiftF2ScopeSlot), slot_by_base);
	return p;
}

/* The members of the journal, ascending and without repeats */
static uint32
sorted_members(int64 *v, uint32 n)
{
	uint32		u = 0;

	qsort(v, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || v[u - 1] != v[i])
			v[u++] = v[i];
	return u;
}

/* The summary after a compaction, pair edits, or both at once: each takes the one pass that rebuilds only the nodes it touches */
static void
refresh_object(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const PartDiff *diff, const SiftConnKeys *changed, const SiftScopeGranSource *src, StringInfo out)
{
	SiftScopePartSwap swap = {.old_gens = diff->retired,.nold = diff->nretired,.added = diff->added,.nadded = diff->nadded};
	SiftScopeDirty *dirty = NULL;
	const bool	parts = diff->nretired > 0 || diff->nadded > 0;
	uint32		nd = 0;

	if (changed->n > 0)
	{
		int64	   *members = memcpy(palloc(changed->n * sizeof(int64)), changed->keys, changed->n * sizeof(int64));

		nd = sift_scope_dirty_fast(old, pm, members, sorted_members(members, changed->n), &dirty);
	}
	if (parts && nd > 0)
	{
		sift_scope_refresh_combined(old, spec, pm, &swap, dirty, nd, src, out, NULL);
		sift_f2_scope_refreshes.combined++;
	}
	else if (parts)
	{
		sift_scope_refresh_parts(old, spec, pm, &swap, src, out, NULL);
		sift_f2_scope_refreshes.parts++;
	}
	else
	{
		sift_scope_refresh_dirty(old, spec, pm, dirty, nd, src, out, NULL);
		sift_f2_scope_refreshes.dirty++;
	}
}

static bool
rebuild_smaller(const PartDiff *d)
{
	return d->added_rows > d->kept_rows;
}

/* The parts added since the summary are left to the overlay of the reads while they are a tenth of the rows it names at most and fewer than half of the rows an overlay may hold */
static bool
overlay_serves(const PartDiff *d)
{
	return d->added_rows * 100 <= d->kept_rows * SIFT_SCOPE_GROWTH_PCT && d->added_rows < SIFT_SCOPE_OVERLAY_MAX_ROWS / 2;
}

static SiftManifestScopeRef
refresh_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	SiftScopeMeta old;
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS] = {0};
	SiftConnKeys changed = {0};
	PartDiff	diff;
	SiftF2ScopeCfg cfg = *base;
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	SiftF2ScopeParts *p;
	SiftScopeGranSource src;
	ScopeObjectOutput out = {.limit = object_inline_limit()};
	SiftScopeWrite output = {.append = object_append, .arg = &out};
	ScopeObjectOutput rebuilt = {.limit = out.limit};
	SiftScopeWrite scratch = {.append = object_append, .arg = &rebuilt, .read = object_read};
	uint64		gen;
	SiftManifestScopeRef ref;
	uint32		member_cap = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 64), MaxAllocSize / 64);
	bool		known;

	if (!buildable(heap, rel, store, base, mr, snap))
		return (SiftManifestScopeRef) {0};
	if (!sift_f2s_object(rel, base->ord, &old, 0))
	{
		sift_f2_scope_refreshes.full++;
		return build_one(heap, rel, store, base, mr, snap);
	}
	if (old.hdr.schema_hash != store->schema->hash || !sift_f2s_maps_of(&cfg, store, &old) ||
		sift_f2s_stored_measures(&cfg, &old) != cfg.shape.nmeas)
	{
		sift_scope_meta_close(&old);
		sift_f2_scope_refreshes.full++;
		return build_one(heap, rel, store, base, mr, snap);
	}
	diff_parts(rel, &old, mr, &diff);
	for (int j = 0; j < sift_scope_njournals(base->spec); j++)
		memcpy(&stamp[j], old.hdr.stamps[j].raw, sizeof(SiftConnStamp));
	known = sift_scope_vouch(rel, base->ord, stamp, snap) == SIFT_CONN_OK &&
		sift_scope_changed(rel, base->ord, stamp, snap, member_cap, NULL, 0, NULL, &changed) == SIFT_CONN_OK;
	if (known && changed.n == 0 && diff.nretired == 0 && diff.nadded > 0 && overlay_serves(&diff))
	{
		sift_scope_meta_close(&old);
		return (SiftManifestScopeRef) {0};
	}
	if (!known || rebuild_smaller(&diff))
	{
		sift_scope_meta_close(&old);
		sift_f2_scope_refreshes.full++;
		return build_one(heap, rel, store, base, mr, snap);
	}
	sift_f2s_cfg_rings_of(&cfg, store, &old);
	gen = sift_manifest_new_gen(rel, 1);
	spec_init(rel, store, &cfg, snap, gen, &spec);
	spec.flags |= old.hdr.flags & (SIFT_SMETA_CLUSTERED | SIFT_SMETA_CODED_MEM |
								   SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL |
								   SIFT_SMETA_ENTITY_MONTH);
	if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL))
		spec.null_filter_leaf = sift_scope_null_filter_leaf(&old);
	if (old.ndims_meta > 0)
		memcpy(spec.dim_desc, old.dim_desc, (Size) Min(old.ndims_meta, SIFT_SCOPE_DIMS_CAP) * sizeof(SiftScopeDimDesc));
	cfg.mem = sift_f2s_mem_open(heap, rel, store, &cfg, true);
	pm = sift_f2s_load_pairs(heap, rel, &cfg, snap, sift_f2s_key_map(heap, rel, cfg.spec, true), true);
	cfg.mem = sift_f2s_mem_open(heap, rel, store, &cfg, false);
	if (cfg.mem != NULL && changed.n > 0)
	{
		changed.n = sorted_members(changed.keys, changed.n);
		if (!sift_f2s_mem_translate(&cfg, &changed.keys, &changed.n, member_cap))
		{
			sift_spm_free(pm);
			sift_scope_meta_close(&old);
			sift_f2_scope_refreshes.full++;
			return build_one(heap, rel, store, base, mr, snap);
		}
	}
	p = refresh_parts(heap, rel, store, &cfg, snap, pm, mr, &old);
	if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL))
		p->excl_leaf = spec.null_filter_leaf;
	src = sift_f2s_source(p);
	initStringInfo(&out.bytes);
	initStringInfo(&rebuilt.bytes);
	spec.output = &output;
	spec.scratch = &scratch;
	refresh_object(&old, &spec, pm, &diff, &changed, &src, &out.bytes);
	if (rebuilt.file != NULL)
		BufFileClose(rebuilt.file);
	else
		pfree(rebuilt.bytes.data);
	ref = write_object(rel, cfg.ord, &out, output.len, gen, pm->nkeys, (ScopeChunkReader *) old.chunk_reader, NULL);
	sift_spm_free(pm);
	MemoryContextDelete(p->gcx);
	sift_scope_meta_close(&old);
	return ref;
}

int
sift_f2_scope_refresh(Relation rel)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const int	nscope = sift_f2s_nscopes(store);
	SiftManifestScopeRef *news;
	bool	   *needs_refresh;
	SiftManifestRead mr;
	Snapshot	snap;
	Relation	heap;
	int			stale = 0,
				nnews = 0;

	if (nscope == 0)
		return 0;
	needs_refresh = palloc(nscope * sizeof(bool));
	for (int s = 0; s < nscope; s++)
	{
		needs_refresh[s] = sift_f2s_ready(rel, store, s) && !sift_f2_scope_current(rel, s);
		stale += needs_refresh[s];
	}
	if (stale == 0)
		return 0;
	news = palloc(stale * sizeof(SiftManifestScopeRef));
	heap = sift_f2s_is_table(store) ? rel : table_open(sift_scope_fact_oid(rel), AccessShareLock);
	mr = sift_f2_settled_manifest(rel, &store->spec);
	snap = sift_f2s_fresh_snapshot();
	for (int s = 0; s < nscope; s++)
	{
		SiftF2ScopeCfg sc;
		SiftManifestScopeRef ref;

		if (!needs_refresh[s])
			continue;
		sift_vacuum_delay_point();
		sift_f2_pace_pay();
		sift_f2s_cfg(rel, store, s, &sc);
		ref = build_scratch(refresh_one, heap, rel, store, &sc, &mr, snap);
		if (ref.flags & SIFT_SCOPEREF_ACTIVE)
			news[nnews++] = ref;
	}
	commit_scopes(rel, &mr, news, nnews);
	UnregisterSnapshot(snap);
	if (heap != rel)
		table_close(heap, NoLock);
	return nnews;
}

bool
sift_f2_scope_blocks(Relation rel, int ord, SiftExtent **ext, int *n)
{
	SiftManifestScopeRef ref = current_refs(rel, ord + 1)[ord];

	if (!(ref.flags & SIFT_SCOPEREF_ACTIVE))
		return false;
	*ext = sift_part_blocks(sift_part_open(rel, ref.header_blk, ref.meta_gen, 0), n);
	return true;
}

typedef struct ScopeCopy
{
	Relation	rel;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	pg_crc32c	crc;
} ScopeCopy;

static void
copy_summary(void *arg, uint64 off, uint64 len, char *out)
{
	ScopeCopy  *copy = arg;

	sift_part_read_section_bytes(copy->rel, copy->part, copy->sec, off, len, out);
	COMP_CRC32C(copy->crc, out, len);
	if (off + len == copy->sec->len)
	{
		FIN_CRC32C(copy->crc);
		if (!EQ_CRC32C(copy->crc, copy->sec->crc32c))
			SIFT_SEG_CORRUPT(copy->rel, copy->part->hdr.part_gen, "Scope section checksum mismatch.");
	}
}

void
sift_f2_scope_move(Relation rel, int ord)
{
	int			nscope = sift_f2s_nscopes(sift_f2_store_open(rel));
	SiftManifestScopeRef *refs = current_refs(rel, nscope);
	SiftPart   *part = sift_part_open(rel, refs[ord].header_blk, refs[ord].meta_gen, 0);
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_HDR);
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	SiftManifestScopeRef ref;
	ScopeCopy	copy = {.rel = rel,.part = part,.sec = sec};
	SiftSecInput input = {.tag = SEC_SCOPE_HDR,.flags = SIFT_SEC_FLAG_REQUIRED};

	if (sec == NULL)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Missing scope section.");
	if (sec->flags & SIFT_SEC_FLAG_INLINE)
		input.data = sift_part_read_section(rel, part, SEC_SCOPE_HDR, &input.len);
	else
	{
		INIT_CRC32C(copy.crc);
		input.len = sec->len;
		input.fill = copy_summary;
		input.fill_arg = &copy;
	}
	ref = write_summary(rel, ord, &input, sift_manifest_new_gen(rel, 1), (uint32) part->hdr.nrows);
	commit_scopes(rel, &mr, &ref, 1);
}
