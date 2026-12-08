/*
 * col/f2/scope/build.c - the build and the refresh of the summaries of a scope (f2_scope.h), for an index and for a sift_table: the part each summary is kept in, the build over the entity parts of the
 * manifest, the refresh of the ones that are not what the parts and the pairs are now, and the blocks of a summary.
 */
#include "postgres.h"

#include "storage/buffile.h"
#include "storage/bufmgr.h"

#include "port/pg_crc32c.h"

#include "access/relation.h"
#include "utils/snapmgr.h"

#include "col/f2/scope/scope.h"
#include "col/f2/part/vis.h"
#include "col/scope/scope.h"
#include "core/compat.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/gate.h"
#include "core/horizon.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/maint/pacer.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/sift.h"
#include "core/tempfile.h"

#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"

/* The part a summary is kept in: one section, the object (written through BAS_BULKWRITE ring to avoid shared_buffers pollution) */
SiftManifestScopeRef
sift_f2s_write_summary(Relation rel, int ord, const SiftSecInput *sec, uint64 gen, uint32 nkeys)
{
	SiftPartIn	in = {.part_id = 0,.part_gen = gen,.level = 0,.ncols = 0,.flags = SIFT_PART_FLAG_SCOPE,.nrows = nkeys,.ngranules = 0,.granule_rows = SIFT_GRANULE_ROWS,
	.min_xid = sift_xid_to_fxid(FrozenTransactionId),.max_xid = sift_xid_to_fxid(FrozenTransactionId),.sections = sec,.nsections = 1,.inline_extent_cap = -1,.bulk_tail = true};
	BufferAccessStrategy ring = GetAccessStrategy(BAS_BULKWRITE);
	BufferAccessStrategy prev_ring = sift_maint_ring;
	SiftPartDesc d = {0};

	sift_f2s_unnamed_written(rel);
	sift_maint_ring = ring;
	PG_TRY();
	{
		d = sift_part_write(rel, &in);
	}
	PG_CATCH();
	{
		sift_maint_ring = prev_ring;
		FreeAccessStrategy(ring);
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_maint_ring = prev_ring;
	FreeAccessStrategy(ring);
	return (SiftManifestScopeRef) {.scope_ord = ord,.flags = SIFT_SCOPEREF_ACTIVE,.header_blk = d.header_blk,.meta_gen = gen};
}

/* Already ZSTD-packed chunk_tree output buffer: supports in-place write_at for header patching */
typedef struct PackedObjectOutput
{
	StringInfoData bytes;
	BufFile    *file;
	uint64		limit;
} PackedObjectOutput;

static void
packed_append(void *arg, const void *bytes, uint64 len)
{
	PackedObjectOutput *obj = arg;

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
packed_read(void *arg, uint64 off, uint64 len, void *dst)
{
	PackedObjectOutput *obj = arg;

	if (obj->file != NULL)
		sift_f2_scope_file_read(obj->file, off, len, dst);
	else
		memcpy(dst, obj->bytes.data + off, len);
}

static void
packed_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	PackedObjectOutput *obj = arg;

	if (obj->file != NULL)
	{
		sift_f2_scope_file_seek(obj->file, off);
		BufFileWrite(obj->file, bytes, (Size) n);
	}
	else
		memcpy(obj->bytes.data + off, bytes, n);
}

void
sift_f2s_obj_init(ScopeObjectOutput *obj, uint64 limit)
{
	obj->limit = limit;
	sift_scpool_init(&obj->pool, CurrentMemoryContext, limit);
}

void
sift_f2s_obj_close(ScopeObjectOutput *obj)
{
	sift_scpool_close(&obj->pool);
}

void
sift_f2s_obj_append(void *arg, const void *bytes, uint64 len)
{
	sift_scpool_append(&((ScopeObjectOutput *) arg)->pool, bytes, len);
}

void
sift_f2s_obj_read(void *arg, uint64 off, uint64 len, void *dst)
{
	sift_scpool_read(&((ScopeObjectOutput *) arg)->pool, off, len, dst);
}

uint64
sift_f2s_obj_limit(void)
{
	return sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1));
}

static void
packed_close(PackedObjectOutput *packed, void (*close_file) (BufFile *volatile *))
{
	if (packed->file != NULL)
		close_file(&packed->file);
	else if (packed->bytes.data != NULL)
		pfree(packed->bytes.data);
	packed->bytes = (StringInfoData) {0};
}

/* The object in obj packed into chunks and written as the summary of scope ord; obj is closed before the packed bytes go to the relation */
SiftManifestScopeRef
sift_f2s_write_object(Relation rel, int ord, ScopeObjectOutput *obj, uint64 len, uint64 gen, uint32 nkeys,
					  uint32 smeta_flags, ScopeChunkReader *old_ctree, const bool *chunk_dirty, bool prebuilt)
{
	SiftSecInput section = {.tag = SEC_SCOPE_HDR,.flags = SIFT_SEC_FLAG_REQUIRED};
	PackedObjectOutput *packed = palloc0(sizeof(PackedObjectOutput));
	SiftScopeSection raw = sift_scpool_section(&obj->pool);
	SiftScopeWrite pw = {.append = packed_append, .arg = packed, .read = packed_read, .write_at = packed_write_at};
	SiftManifestScopeRef ref;
	MemoryContext cx = CurrentMemoryContext;

	(void) len;
	if ((smeta_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 &&
		RelationGetNumberOfBlocks(rel) > 0 && sift_meta_is_f2(rel) &&
		(sift_col_meta_read(rel).common.compat_flags & SIFT_F21_L1_MEAS_ONLY) == 0)
		sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_1, SIFT_F21_L1_MEAS_ONLY);
	packed->limit = obj->limit;
	initStringInfo(&packed->bytes);
	PG_TRY();
	{
		if (prebuilt)
			sift_scope_ctree_pack_prebuilt(&raw, &pw);
		else
			sift_scope_ctree_pack(&raw, &pw, old_ctree, chunk_dirty);
		sift_f2s_obj_close(obj);
		if (packed->file != NULL)
		{
			section.len = pw.len;
			section.fill = sift_f2_scope_file_read;
			section.fill_arg = packed->file;
		}
		else
		{
			section.data = packed->bytes.data;
			section.len = packed->bytes.len;
		}
		ref = sift_f2s_write_summary(rel, ord, &section, gen, nkeys);
		packed_close(packed, sift_buffile_close);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_scpool_close_unwind(&obj->pool);
		packed_close(packed, sift_buffile_close_unwind);
		ReThrowError(e);
	}
	PG_END_TRY();
	pfree(packed);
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

uint64
sift_f2s_build_mem(const SiftF2ScopeCfg *cfg)
{
	uint64		maint = (uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) >> (cfg->run != NULL && cfg->run->sort_resident);

	return Max(maint, Min((uint64) sift_limit(scope_build_mem_min, SIFT_SCOPE_BUILD_MEM_MIN), maint * 2));
}

void
sift_f2s_spec_init(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, Snapshot snap, uint64 gen, SiftScopeBuildSpec *spec)
{
	*spec = (SiftScopeBuildSpec) {.map_meas = sc->map_meas,.list_meas = sc->list_meas,.dset_filter_meas = (int16) sc->dset_filter_meas,.scope_ord = sc->ord,.member_leaf = sc->member_leaf,.time_leaf = sc->time_leaf,.ntopk_rings = sc->nrings,
	.schema_hash = store->schema->hash,.mem_budget = sift_f2s_build_mem(sc),.meta_epoch = gen};
	sift_f2s_spec_shape(spec, sc);
	memset(spec->extra_leaf, 0xFF, sizeof(spec->extra_leaf));
	for (int q = 1; q < sc->nrings; q++)
		spec->extra_leaf[q - 1] = (int16) sc->ring_leaf[q - 1];
	for (int d = 0; d < sc->shape.ndims; d++)
		spec->dim_desc[d] = sc->dim_desc[d];
	build_stamps(rel, sc->ord, sc->spec, snap, spec);
	if (sc->time_leaf >= 0)
		spec->flags |= SIFT_SMETA_ENTITY_MONTH;
	if (sc->shape.ndsets > 0)
		spec->flags |= SIFT_SMETA_DSETS;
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
detect_dual_excl_leaf(const SiftF2sShapes *shapes, const SiftF2Store *store, const SiftF2ScopeCfg *cfg)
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
		if (!shapes->direct(shapes->arg, i))
			continue;
		shapes->shape(shapes->arg, i, &sh);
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
pick_rings(const SiftF2sShapes *shapes, SiftF2ScopeCfg *cfg, const SiftF2Store *store, SiftScopeBuildSpec *spec)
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

		if (kind == 0 || i == cfg->member_leaf || i == cfg->time_leaf || !sift_f2s_kept(store, cfg->spec, i) || !shapes->direct(shapes->arg, i))
			continue;
		shapes->shape(shapes->arg, i, &sh);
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

int16
sift_f2s_decide(const SiftF2sShapes *shapes, SiftF2ScopeCfg *cfg, const SiftF2Store *store, uint32 cluster, SiftScopeBuildSpec *spec)
{
	int16		excl_leaf;

	pick_rings(shapes, cfg, store, spec);
	spec->flags |= cluster;
	excl_leaf = detect_dual_excl_leaf(shapes, store, cfg);
	if (excl_leaf >= 0)
	{
		spec->flags |= SIFT_SMETA_DUAL_EXCL;
		spec->null_filter_leaf = excl_leaf;
	}
	return excl_leaf;
}

static bool
parts_direct(void *arg, int leaf)
{
	return sift_f2s_leaf_direct(arg, leaf);
}

static void
parts_shape(void *arg, int leaf, SiftF2LeafShape *sh)
{
	sift_f2s_leaf_shape(arg, leaf, sh);
}

static SiftF2sShapes
sift_f2s_parts_shapes(SiftF2ScopeParts *p)
{
	return (SiftF2sShapes) {p, parts_direct, parts_shape};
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
sift_f2s_clustering(SiftF2ScopeParts *p, const SiftScopePairMap *pm)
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
bool
sift_f2s_buildable(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap)
{
	SiftF2ScopeParts *p;
	bool		ok;

	if (!sift_f2s_is_table(store))
		return true;
	p = sift_f2s_parts_new(rel, store, heap, cfg, snap, NULL, sift_f2s_parts_in_manifest(mr));
	sift_f2s_parts_of_manifest(p, mr);
	ok = sift_f2s_parts_exact(p) && sift_f2s_deltas_clear(rel, store, cfg->ord, mr);
	if (p->gcx != NULL)
		MemoryContextDelete(p->gcx);
	return ok;
}

uint64
sift_f2s_parts_rows(const SiftF2ScopeParts *p)
{
	uint64		n = 0;

	for (int i = 0; i < p->n; i++)
		n += p->s[i].d.nrows;
	return n;
}

/* The granules of every part summarized by one builder */
static void
build_serial(SiftF2ScopeParts *p, SiftScopePairMap *pm, const SiftScopeBuildSpec *spec, const SiftScopeDimPlan *dim_plan, StringInfo out)
{
	SiftScopeBuild *b = sift_scope_build_begin(spec, pm);
	SiftScopeGranSource src = sift_f2s_source(p);

	p->dim_plan = dim_plan;
	sift_f2s_dims_seed(b, dim_plan);
	for (int i = 0; i < p->n; i++)
		(void) sift_scope_build_add_part(b, p->s[i].part_gen, p->s[i].ng);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, out, SIFT_SCOPE_BUILD_STATS);
}

/* keep_pairs: the summary keeps the pairs even when a read can probe them in their btree, for the validation of a concurrent build to diff them (prebuilt.c) */
static SiftManifestScopeRef
build_summary(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap, bool keep_pairs)
{
	SiftF2ScopeCfg cfg = *base;
	SiftScopeMapMeasures maps = {0};
	SiftScopeListMeasures lists = {0};
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	SiftF2ScopeParts *p;
	SiftF2ScopePar *par;
	SiftF2sShapes shapes;
	ScopeObjectOutput out = {.limit = sift_f2s_obj_limit()};
	SiftScopeWrite output = {.append = sift_f2s_obj_append, .arg = &out};
	uint64		gen = sift_manifest_new_gen(rel, 1);
	SiftManifestScopeRef ref;
	int16		excl_leaf;

	cfg.nrings = cfg.time_leaf >= 0 ? 1 : 0;
	cfg.mem = sift_f2s_mem_open(heap, rel, store, &cfg, true);
	pm = sift_f2s_build_pairs(heap, rel, &cfg, snap, sift_f2s_key_map(heap, rel, cfg.spec, true));
	pm->from_btree &= !(keep_pairs && pm->probe == NULL);
	cfg.mem = sift_f2s_mem_open(heap, rel, store, &cfg, false);
	p = sift_f2s_parts_new(rel, store, heap, &cfg, snap, pm, sift_f2s_parts_in_manifest(mr));
	sift_f2s_parts_of_manifest(p, mr);
	par = sift_f2s_par_begin(heap, rel, &cfg, pm, p, snap);
	if (par == NULL || !sift_f2s_maps_possible(store, &cfg) || !sift_f2s_par_maps(par, store, &cfg, &maps))
		sift_f2s_maps_infer(p, &cfg, &maps);
	sift_f2s_lists_infer(p, &cfg, &lists);
	sift_f2s_spec_init(rel, store, &cfg, snap, gen, &spec);
	spec.flags |= cfg.mem != NULL ? SIFT_SMETA_CODED_MEM : 0;
	SiftScopeDimPlan dim_plan = {0};

	shapes = sift_f2s_parts_shapes(p);
	excl_leaf = sift_f2s_decide(&shapes, &cfg, store, sift_f2s_clustering(p, pm), &spec);
	p->excl_leaf = excl_leaf;
	sift_f2s_dims_infer(p, &cfg, &spec, &dim_plan);
	if (sift_f2s_use_l1_meas_only(rel, &spec.shape))
		spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
	spec.nrows = sift_f2s_parts_rows(p);
	sift_f2s_obj_init(&out, sift_f2s_obj_limit());
	spec.output = &output;
	if (par != NULL && sift_f2s_par_build(par, &cfg, excl_leaf, &spec, &dim_plan, NULL))
		SIFT_SCOPE_NOTE("parallel", false);
	else
	{
		build_serial(p, pm, &spec, &dim_plan, NULL);
		SIFT_SCOPE_NOTE("build", true);
	}
	for (int i = 0; i < p->n; i++)
		sift_f2_scope_refreshes.reread_granules += p->s[i].ng;
	ref = sift_f2s_write_object(rel, cfg.ord, &out, output.len, gen, pm->nkeys, spec.flags, NULL, NULL, keep_pairs);
	sift_spm_free(pm);
	if (p->gcx != NULL)
		MemoryContextDelete(p->gcx);
	return ref;
}

SiftManifestScopeRef
sift_f2s_build_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	return build_summary(heap, rel, store, base, mr, snap, false);
}

static SiftManifestScopeRef
prebuild_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	return build_summary(heap, rel, store, base, mr, snap, true);
}

/* What one summary takes to build (the parts it opens, the pairs, the object) lives in a context of its own, the reference to the part it wrote is all that stays */
SiftManifestScopeRef
sift_f2s_build_scratch(ScopeBuilder one, Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope summary"),
				old = MemoryContextSwitchTo(cx);
	SiftManifestScopeRef ref = one(heap, rel, store, base, mr, snap);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	sift_mem_trim_os();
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
		if (j == nrefs || refs[j].scope_ord != prev->scope_ord || !(prev->flags & SIFT_SCOPEREF_HELD) ||
			prev->header_blk == refs[j].header_blk)
			continue;
		ext = sift_part_blocks(sift_part_open(rel, prev->header_blk, prev->meta_gen, 0), &nb);
		release = release ? repalloc(release, (*nrel + nb) * sizeof(SiftExtent)) : palloc(nb * sizeof(SiftExtent));
		memcpy(release + *nrel, ext, nb * sizeof(SiftExtent));
		*nrel += nb;
	}
	return release;
}

SiftManifestScopeRef *
sift_f2s_expect_refs(Relation rel, int nscope)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *old = sift_manifest_read_scopes(rel, &meta, &n);
	SiftManifestScopeRef *cur = palloc0(Max(nscope, 1) * sizeof(SiftManifestScopeRef));

	for (int s = 0; s < nscope; s++)
		cur[s].scope_ord = (uint16) s;
	for (int i = 0; i < n; i++)
		if (old[i].scope_ord < nscope)
			cur[old[i].scope_ord] = old[i];
	return cur;
}

static SiftExtent *
refs_extents(Relation rel, const SiftManifestScopeRef *refs, int nrefs, int *nrel)
{
	SiftExtent *release = NULL;
	int			cap = 0;

	*nrel = 0;
	for (int i = 0; i < nrefs; i++)
	{
		int			nb;
		SiftExtent *ext;

		if (!(refs[i].flags & SIFT_SCOPEREF_HELD))
			continue;
		ext = sift_part_blocks(sift_part_open(rel, refs[i].header_blk, refs[i].meta_gen, 0), &nb);
		if (nb == 0)
			continue;
		if (*nrel + nb > cap)
		{
			Size		need = (Size) (*nrel + nb);
			Size		limit = MaxAllocSize / sizeof(SiftExtent);
			Size		grown = Min(Max((Size) cap * 2, Max((Size) 8, need)), limit);

			cap = (int) Max(grown, need);
			release = release ? repalloc(release, (Size) cap * sizeof(SiftExtent)) : palloc((Size) cap * sizeof(SiftExtent));
		}
		memcpy(release + *nrel, ext, (Size) nb * sizeof(SiftExtent));
		*nrel += nb;
	}
	return release;
}

/* Publish the new summaries in scope order and release the blocks of the summaries (active or prebuilt) they replace in the same commit; returns true if any old extents were released */
bool
sift_f2s_commit_scopes(Relation rel, SiftManifestScopeRef *refs, int nrefs, volatile bool *committed)
{
	int			nrel;
	SiftExtent *release;

	if (nrefs == 0)
		return false;
	release = replaced_extents(rel, refs, nrefs, &nrel);
	SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);
	(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_scopes = refs,.nupdate_scopes = nrefs,.committed = committed,.release = release,.nrelease = nrel});
	sift_f2s_unnamed_named(rel);
	return nrel > 0;
}

static bool
scopes_match_expect(Relation rel, const SiftManifestScopeRef *expect, int nrefs)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *cur = sift_manifest_read_scopes(rel, &meta, &n);
	bool		ok = true;

	for (int i = 0; i < nrefs && ok; i++)
	{
		bool		found = (expect[i].flags == 0);

		for (int j = 0; j < n; j++)
			if (cur[j].scope_ord == expect[i].scope_ord)
			{
				found = expect[i].flags != 0 &&
					cur[j].flags == expect[i].flags &&
					cur[j].header_blk == expect[i].header_blk &&
					cur[j].meta_gen == expect[i].meta_gen;
				break;
			}
		ok = found;
	}
	if (cur != NULL)
		pfree(cur);
	return ok;
}

/* The blocks of summaries that no commit named go back to the free space map */
static void
release_made(Relation rel, SiftManifestScopeRef *refs, int nrefs)
{
	int			nmade = 0;
	SiftExtent *made = refs_extents(rel, refs, nrefs, &nmade);

	for (int i = 0; i < nrefs; i++)
		refs[i].flags = 0;
	if (nmade > 0)
		sift_fsm_release(rel, made, nmade, InvalidFullTransactionId);
	if (made != NULL)
		pfree(made);
}

void
sift_f2s_release_made_quiet(Relation rel, SiftManifestScopeRef *refs, int nrefs)
{
	if (refs == NULL || nrefs <= 0)
		return;
	for (int i = 0; i < nrefs; i++)
	{
		if ((refs[i].flags & SIFT_SCOPEREF_HELD) != 0 && refs[i].header_blk != InvalidBlockNumber)
			sift_fsm_release_part_quiet(rel, refs[i].header_blk, refs[i].meta_gen, 0);
		refs[i].flags = 0;
	}
}

/* Compare-and-swap variant for concurrent scope refreshes: rejects stale summaries if another refresh committed first */
static bool
match_and_collect_expect(Relation rel, const SiftManifestScopeRef *expect, int nrefs, SiftExtent **release_out, int *nrel_out)
{
	volatile bool matched = false;
	SiftExtent *volatile release = NULL;
	int volatile nrel = 0;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		matched = scopes_match_expect(rel, expect, nrefs);
		if (matched)
			release = refs_extents(rel, expect, nrefs, (int *) &nrel);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	*release_out = release;
	*nrel_out = nrel;
	return matched;
}

bool
sift_f2s_commit_scopes_cas(Relation rel, SiftManifestScopeRef *refs, const SiftManifestScopeRef *expect, int nrefs)
{
	int			nrel = 0;
	SiftExtent *volatile release = NULL;
	bool		matched = false;
	volatile bool applied = false;
	volatile bool committed = false;
	MemoryContext old_cx = CurrentMemoryContext;

	if (nrefs == 0)
		return true;
	PG_TRY();
	{
		matched = match_and_collect_expect(rel, expect, nrefs, (SiftExtent **) &release, &nrel);
		if (matched)
		{
			applied = true;
			SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);
			(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_scopes = refs,.nupdate_scopes = nrefs,.expect_scopes = expect,.scope_applied = &applied,
				.committed = &committed,.release = release,.nrelease = nrel});
		}
		if (!applied)
			release_made(rel, refs, nrefs);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (!(committed && applied))
		{
			sift_f2s_release_made_quiet(rel, refs, nrefs);
			sift_fsm_note_orphans(&rel->rd_locator);
		}
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	if (release != NULL)
		pfree(release);
	sift_f2s_unnamed_named(rel);
	return applied;
}

static bool
pending(Relation rel, const SiftF2Store *store, int s, uint32 done)
{
	return (done & (1u << s)) == 0 && sift_f2s_supported(rel, store, s);
}

bool
sift_f2_scope_pending(Relation rel, uint32 done)
{
	SiftF2Store *store = sift_f2_store_open(rel);

	for (int s = 0; s < sift_f2s_nscopes(store); s++)
		if (pending(rel, store, s, done))
			return true;
	return false;
}

/* Every supported scope but those of done summarized by one, published under flags in one commit */
static bool
build_all(Relation heap, Relation rel, ScopeBuilder one, uint8 flags, const SiftF2ScopeRun *run, uint32 done)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const int	nscope = sift_f2s_nscopes(store);
	SiftManifestRead mr = sift_f2_settled_manifest(rel, &store->spec);
	Snapshot	snap = RegisterSnapshot(GetLatestSnapshot());
	SiftManifestScopeRef *refs = palloc(nscope * sizeof(SiftManifestScopeRef));
	volatile int nrefs = 0;
	volatile bool committed = false;
	bool		replaced = false;
	MemoryContext old_cx = CurrentMemoryContext;

	PG_TRY();
	{
		for (int s = 0; s < nscope; s++)
		{
			SiftF2ScopeCfg sc;

			if (!pending(rel, store, s, done))
				continue;
			sift_f2s_cfg(rel, store, s, &sc);
			sc.run = run;
			refs[nrefs] = sift_f2s_build_scratch(one, heap, rel, store, &sc, &mr, snap);
			refs[nrefs].flags = flags;
			nrefs++;
		}
		replaced = sift_f2s_commit_scopes(rel, refs, nrefs, &committed);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (!committed)
		{
			sift_f2s_release_made_quiet(rel, refs, nrefs);
			if (nrefs > 0)
				sift_fsm_note_orphans(&rel->rd_locator);
		}
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	UnregisterSnapshot(snap);
	return replaced;
}

void
sift_f2_scope_build(Relation heap, Relation rel, uint32 done)
{
	(void) build_all(heap, rel, sift_f2s_build_one, SIFT_SCOPEREF_ACTIVE, &(SiftF2ScopeRun) {0}, done);
}

void
sift_f2_scope_prebuild(Relation heap, Relation rel, uint32 done)
{
	(void) build_all(heap, rel, prebuild_one, SIFT_SCOPEREF_PREBUILT, &(SiftF2ScopeRun) {.concurrent = true}, done);
}

bool
sift_f2_scope_validate(Relation heap, Relation rel)
{
	return build_all(heap, rel, sift_f2s_validate_one, SIFT_SCOPEREF_ACTIVE, &(SiftF2ScopeRun) {.concurrent = true,.sort_resident = true}, 0);
}

bool
sift_f2_scope_blocks(Relation rel, int ord, SiftExtent **ext, int *n)
{
	volatile bool active = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestScopeRef ref = current_refs(rel, ord + 1)[ord];

		if (ref.flags & SIFT_SCOPEREF_ACTIVE)
		{
			*ext = sift_part_blocks(sift_part_open(rel, ref.header_blk, ref.meta_gen, 0), n);
			active = true;
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return active;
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
		if (!(copy->sec->flags & SIFT_SEC_FLAG_NO_CRC) && !EQ_CRC32C(copy->crc, copy->sec->crc32c))
			SIFT_SEG_CORRUPT(copy->rel, copy->part->hdr.part_gen, "Scope section checksum mismatch.");
	}
}

void
sift_f2_scope_move(Relation rel, int ord)
{
	int			nscope = sift_f2s_nscopes(sift_f2_store_open(rel));
	SiftManifestScopeRef expect = {0};
	SiftManifestScopeRef ref = {0};
	volatile bool moved = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestScopeRef *refs = current_refs(rel, nscope);

		expect = refs[ord];
		if (expect.flags & SIFT_SCOPEREF_ACTIVE)
		{
			SiftPart   *part = sift_part_open(rel, expect.header_blk, expect.meta_gen, 0);
			const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_HDR);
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
			ref = sift_f2s_write_summary(rel, ord, &input, sift_manifest_new_gen(rel, 1), (uint32) part->hdr.nrows);
			moved = true;
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (moved)
		(void) sift_f2s_commit_scopes_cas(rel, &ref, &expect, 1);
}

bool
sift_f2_scope_move_tail(Relation rel, int ord, uint64 gen, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto)
{
	SiftManifestScopeRef cur = {0};
	SiftPartMove mv = {0};
	SiftManifestScopeRef upd;
	volatile bool moved = false;
	bool		applied = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		cur = current_refs(rel, ord + 1)[ord];
		if ((cur.flags & SIFT_SCOPEREF_ACTIVE) && cur.meta_gen == gen && cur.header_blk == header)
		{
			SiftPart   *part = sift_part_open(rel, cur.header_blk, cur.meta_gen, 0);

			if (!part->is_packed && part->remote == NULL)
			{
				sift_f2s_unnamed_written(rel);
				mv = sift_part_move_tail(rel, part, cut, to, nto);
				moved = true;
			}
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (!moved)
	{
		if (nto > 0)
			sift_fsm_release(rel, to, nto, InvalidFullTransactionId);
		return false;
	}
	upd = cur;
	upd.header_blk = mv.header_blk;
	(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_scopes = &upd,.nupdate_scopes = 1,.expect_scopes = &cur,.scope_applied = &applied,
		.release = mv.freed,.nrelease = mv.nfreed});
	if (!applied)
		sift_fsm_release(rel, mv.made, mv.nmade, InvalidFullTransactionId);
	sift_f2s_unnamed_named(rel);
	return applied;
}
