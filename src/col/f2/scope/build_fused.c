/*
 * col/f2/scope/build_fused.c - the summaries of an index written with its parts: each participant of the build summarizes a part as soon as it wrote it, while its
 * granules are in cache, so the build of the summaries reads no part again when the index is done.
 *
 * What a summary needs before its first granule is decided up front: the pairs are read, and map measures, dimensions, rollups, rings, and the leaf of the
 * excluded rows are chosen from the first phase of the build (SiftBuildSharedCodecs: exact row/non-null counts, bounded dict frequencies, bounded integer
 * cardinalities, key-presence flags, and variant-exception flags) and the clustering from the pairs (a scope clustered when the member leads the key order).
 * Each part gets an object of its own, its granules numbered from 0. Once the parts are in the manifest the leader verifies, scope by scope, that those decisions
 * hold on the written parts; the objects of each scope that holds are joined in the order of the manifest (sift_scope_merge) and published; any other scope (coded
 * members, map measures the first phase cannot infer) is built after the parts by the participants of a parallel build, alone.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "common/int.h"
#include "storage/buffile.h"
#include "storage/fd.h"
#include "utils/memutils.h"
#include "utils/resowner.h"
#include "utils/snapmgr.h"

#include "col/f2/build/p1_summary.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/scope/scope.h"
#include "core/errctx.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/gate.h"
#include "core/limits.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/tempfile.h"

#include "col/f2/scope/build_fused_int.h"

/* The leaves as the rows of the first phase have them: every leaf reads as the cubes need (an index), its NULLs as the codecs counted them, an integer rising when it leads the key order */
typedef struct CodecShapes
{
	const SiftBuildSharedCodecs *codecs;
	const SiftF2Store *store;
} CodecShapes;

static bool
codec_direct(void *arg, int leaf)
{
	return true;
}

static void
codec_shape(void *arg, int leaf, SiftF2LeafShape *sh)
{
	const CodecShapes *cs = arg;
	const uint64 total = cs->codecs->total_rows;

	*sh = (SiftF2LeafShape) {.nrows = total,.nnull = total - Min(cs->codecs->non_null[leaf], total),.nzones = 1,.nrise = cs->store->key_cols[0] == leaf};
}

/* The pairs and the spec of a scope summarized with the parts: false for one that is built after them */
static bool
prepare(Relation heap, Relation index, SiftF2Store *store, int ord, Snapshot snap, SiftF2ScopeCfg *cfg, SiftScopeBuildSpec *spec, SiftScopePairMap **pm)
{
	sift_f2s_cfg(index, store, ord, cfg);
	cfg->nrings = cfg->time_leaf >= 0 ? 1 : 0;
	if (sift_f2s_mem_open(heap, index, store, cfg, true) != NULL)
		return false;
	*pm = sift_f2s_build_pairs(heap, index, cfg, snap, sift_f2s_key_map(heap, index, cfg->spec, true));
	sift_f2s_spec_init(index, store, cfg, snap, sift_manifest_new_gen(index, 1), spec);
	spec->flags |= SIFT_SMETA_L2_ONLY;
	return true;
}

static bool
fuse_add_bytes(Size *acc, Size count, Size elem)
{
	Size		bytes;
	Size		aligned;

	if (pg_mul_size_overflow(count, elem, &bytes))
		return false;
	aligned = MAXALIGN(bytes);
	if (aligned < bytes || pg_add_size_overflow(*acc, aligned, acc))
		return false;
	return *acc <= MaxAllocHugeSize;
}

static bool
fuse_header_size(int n, int nranges, int max_participants, SiftScopePairMap *const *pm, Size *out)
{
	Size		hdr_bytes;
	Size		size;

	if (pg_mul_size_overflow(sizeof(FuseScope), (Size) n, &hdr_bytes) ||
		pg_add_size_overflow(offsetof(FuseHdr, scope), hdr_bytes, &hdr_bytes))
		return false;
	size = MAXALIGN(hdr_bytes);
	if (size < hdr_bytes || size > MaxAllocHugeSize)
		return false;
	for (int i = 0; i < n; i++)
	{
		if (!fuse_add_bytes(&size, sift_f2s_pair_bytes(pm[i]), 1))
			return false;
	}
	if (!fuse_add_bytes(&size, (Size) n * (Size) max_participants, sizeof(uint64)))
		return false;
	*out = size;
	return true;
}

/* The pairs and decisions of every scope summarized with the parts, under snap: NULL when one is built after them */
static SiftF2ScopeFuse *
fuse_begin(Relation heap, Relation index, SiftF2Store *store, int nranges, int max_p, Snapshot snap)
{
	const int	nscope = sift_f2s_nscopes(store);
	SiftF2ScopeCfg cfg;
	SiftScopeBuildSpec *spec = palloc(sizeof(SiftScopeBuildSpec) * Max(nscope, 1));
	SiftScopePairMap **pm = palloc0(sizeof(SiftScopePairMap *) * Max(nscope, 1));
	int		   *ord = palloc(sizeof(int) * Max(nscope, 1));
	int			n = 0;
	Size		size;
	SiftF2ScopeFuse *fz;
	FuseHdr    *h;

	for (int s = 0; s < nscope; s++)
	{
		if (!sift_f2s_supported(index, store, s))
			continue;
		if (prepare(heap, index, store, s, snap, &cfg, &spec[n], &pm[n]))
			ord[n++] = s;
		else
			sift_f2_scope_refreshes.fused_declined++;
	}
	if (n == 0)
		return NULL;
	if (!fuse_header_size(n, nranges, max_p, pm, &size))
	{
		for (int i = 0; i < n; i++)
			sift_spm_free(pm[i]);
		sift_f2_scope_refreshes.fused_declined++;
		return NULL;
	}
	/* check-memory: allow fused build header holds pair maps of all scopes */
	h = MemoryContextAllocHuge(CurrentMemoryContext, size);
	memset(h, 0, size);
	*h = (FuseHdr) {.nscopes = n,.nranges = nranges,.max_participants = max_p,.nparticipants = 1,.merge_parts_dp = InvalidDsaPointer};
	size = MAXALIGN(offsetof(FuseHdr, scope) + sizeof(FuseScope) * n);
	for (int i = 0; i < n; i++)
	{
		FuseScope  *fs = &h->scope[i];

		*fs = (FuseScope) {.ord = ord[i],.excl_leaf = -1,.gen = spec[i].meta_epoch,.spec = spec[i],
			.pairs_off = size,.pairs = sift_f2s_pair_share(pm[i], FUSE_AT(h, size))};
		fs->spec.map_meas = NULL;
		fs->spec.list_meas = NULL;
		fs->spec.output = fs->spec.scratch = NULL;
		size += MAXALIGN(sift_f2s_pair_bytes(pm[i]));
	}
	h->lens_off = size;
	size += MAXALIGN(sizeof(uint64) * n * max_p);
	fz = palloc0(sizeof(*fz));
	*fz = (SiftF2ScopeFuse) {.heap = heap,.index = index,.h = h,.size = size,.snap = snap,.snap_owner = CurrentResourceOwner,
		.cx = CurrentMemoryContext,.owned = pm,.nowned = n};
	fz->local = palloc0(sizeof(BufFile *) * n * max_p);
	return fz;
}

SiftF2ScopeFuse *
sift_f2_scope_fuse_begin(Relation heap, Relation index, int nranges, int max_participants)
{
	SiftF2Store *store = sift_f2_store_open(index);
	Snapshot	snap;
	SiftF2ScopeFuse *volatile fz = NULL;

	if (sift_f2s_is_table(store) || nranges < 2 || temp_file_limit == 0)
		return NULL;
	snap = RegisterSnapshot(GetLatestSnapshot());
	PG_TRY();
	{
		fz = fuse_begin(heap, index, store, nranges, Max(max_participants, 1), snap);
	}
	PG_CATCH();
	{
		UnregisterSnapshot(snap);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (fz == NULL)
		UnregisterSnapshot(snap);
	return fz;
}

static bool
pack_dim_plans(SiftF2ScopeFuse *fz, const SiftScopeDimPlan *plans)
{
	Size		total = fz->size, at = fz->size;

	for (int s = 0; s < fz->h->nscopes; s++)
		if (plans[s].ndict > 0 && (!fuse_add_bytes(&total, plans[s].ndict, sizeof(uint32)) ||
								   !fuse_add_bytes(&total, sift_f2s_dim_plan_bytes(&plans[s]), 1)))
			return false;
	if (total == fz->size)
		return true;
	fz->h = repalloc_huge(fz->h, total); /* check-memory: allow fused build header holds pair maps and dim plans */
	for (int s = 0; s < fz->h->nscopes; s++)
	{
		FuseScope  *fs = &fz->h->scope[s];
		const SiftScopeDimPlan *p = &plans[s];

		fs->dict_n = p->ndict;
		if (p->ndict == 0)
			continue;
		fs->dict_lens_off = at;
		at += MAXALIGN(sizeof(uint32) * p->ndict);
		fs->dict_data_off = at;
		sift_f2s_dim_plan_pack(p, FUSE_AT(fz->h, fs->dict_lens_off), FUSE_AT(fz->h, fs->dict_data_off));
		at += MAXALIGN(sift_f2s_dim_plan_bytes(p));
	}
	fz->size = at;
	return true;
}

/* Mirrors STOR[STOR-SCOPE-03] (sift_f2s_clustering) on member-ordered granules before parts are written */
static uint32
fuse_clustering(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftScopePairMap *pm, uint64 total_rows)
{
	const uint32 want = sift_spm_cluster_auto(pm);
	const uint64 gran_rows = (uint64) sift_limit(f2_granule_rows, SIFT_GRANULE_ROWS);
	const uint64 eff_gran = Max((gran_rows * 3) / 4, (uint64) 1);
	uint32	   *seen;
	uint64		ng,
				m_per_g,
				homes = 0;
	uint32		sampled = 0,
				epoch = 0;

	if (want == 0 || store->key_cols[0] != cfg->member_leaf || pm->nmembers == 0 || total_rows == 0)
		return 0;
	ng = Max((total_rows + eff_gran - 1) / eff_gran, (uint64) 1);
	m_per_g = Max((uint64) pm->nmembers / ng, (uint64) 1);
	/* check-memory: allow epoch table follows scope keys of the pair map */
	seen = palloc0(sizeof(uint32) * Max(pm->nkeys, 1));
	for (uint64 g = 0; g < ng; g += Max(ng / 16, (uint64) 1), sampled++)
	{
		uint32		lo = (uint32) Min((g * pm->nmembers) / ng, (uint64) pm->nmembers - 1);
		uint32		hi = (uint32) Min((uint64) lo + m_per_g, (uint64) pm->nmembers);
		uint32		u = 0;
		bool		has_unassigned = false;

		epoch++;
		for (uint32 i = lo; i < hi; i++)
		{
			SiftScopeMemberSpan span = sift_spm_member_at(pm, i);

			if (span.first < span.end)
			{
				uint32		ko = sift_spm_ordinal_at(pm, span.first);

				if (seen[ko] != epoch)
				{
					seen[ko] = epoch;
					u++;
				}
			}
			else if (!has_unassigned)
			{
				has_unassigned = true;
				u++;
			}
		}
		homes += u;
	}
	pfree(seen);
	return homes <= (uint64) sampled * Max(2, pm->nkeys / 8) ? want : 0;
}

/* The decisions of one scope from the first phase: false when they need the written parts (it is built after them) */
static bool
decide_one(SiftF2ScopeFuse *fz, SiftF2Store *store, const SiftF2sShapes *shapes, const SiftBuildSharedCodecs *codecs, FuseScope *fs, SiftScopeDimPlan *dim_plan)
{
	SiftScopePairMap pm;
	SiftF2ScopeCfg cfg;

	sift_f2s_cfg(fz->index, store, fs->ord, &cfg);
	cfg.nrings = cfg.time_leaf >= 0 ? 1 : 0;
	if (!sift_f2s_maps_from_p1(store, codecs, &cfg, &fs->maps))
		return false;
	if (!sift_f2s_lists_from_p1(store, codecs, &cfg, &fs->lists))
		return false;
	fs->spec.shape.ndsets = cfg.shape.ndsets;
	fs->spec.dset_filter_meas = (int16) cfg.dset_filter_meas;
	pm = sift_f2s_fuse_pm_view(fz->h, fs);
	fs->excl_leaf = sift_f2s_decide(shapes, &cfg, store, fuse_clustering(store, &cfg, &pm, codecs->total_rows), &fs->spec);
	pm.probe->close(pm.probe->arg);
	if (!sift_f2s_dims_from_p1(store, codecs, &cfg, fs->excl_leaf, &fs->spec, dim_plan))
		return false;
	if (sift_f2s_use_l1_meas_only(fz->index, &fs->spec.shape))
		fs->spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
	fs->spec.map_meas = NULL;
	fs->spec.list_meas = NULL;
	fs->spec.output = fs->spec.scratch = NULL;
	fs->spec.em_dropped = NULL;
	fs->em_dropped = 0;
	fs->nrings = cfg.nrings;
	memcpy(fs->ring_leaf, cfg.ring_leaf, sizeof(fs->ring_leaf));
	memcpy(fs->ring_unit, cfg.ring_unit, sizeof(fs->ring_unit));
	fs->spec.nrows = codecs->total_rows;
	return true;
}

/* Scope s left to the build after the parts, the others summarized with them: its pairs stay unused in the header */
static void
scope_drop(FuseHdr *h, int s)
{
	memmove(&h->scope[s], &h->scope[s + 1], sizeof(FuseScope) * (h->nscopes - s - 1));
	h->nscopes--;
	sift_f2_scope_refreshes.fused_declined++;
}

/* The builder of one scope of one participant: what the parts each participant writes keep (up to 128 MB a participant, a quarter at most) and the pairs of the header leave to the builders */
static uint64
fuse_builder_budget(uint64 total, Size header, int nparticipants, int nscopes)
{
	const uint64 parts = Min(total / 4, (uint64) nparticipants * (UINT64CONST(128) << 20)) + header;

	return Max((total > parts ? total - parts : 0) / Max(nparticipants * nscopes, 1), (uint64) BLCKSZ * 16);
}

bool
sift_f2_scope_fuse_decide(SiftF2ScopeFuse *fz, const SiftBuildSharedCodecs *codecs, int nparticipants)
{
	SiftF2Store *store = sift_f2_store_open(fz->index);
	CodecShapes cs = {codecs, store};
	const SiftF2sShapes shapes = {&cs, codec_direct, codec_shape};
	MemoryContext dcx;
	MemoryContext old;

	if (codecs->non_null == NULL || codecs->scope_cols == NULL || codecs->ncols != store->ncols)
	{
		sift_f2_scope_refreshes.fused_declined++;
		return false;
	}
	dcx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused decide");
	old = MemoryContextSwitchTo(dcx);
	{
		SiftScopeDimPlan *plans = palloc0(sizeof(SiftScopeDimPlan) * Max(fz->h->nscopes, 1));
		bool		packed;

		for (int s = 0; s < fz->h->nscopes;)
		{
			if (decide_one(fz, store, &shapes, codecs, &fz->h->scope[s], &plans[s]))
				s++;
			else
				scope_drop(fz->h, s);
		}
		packed = fz->h->nscopes > 0 && pack_dim_plans(fz, plans);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(dcx);
		if (!packed)
			return false;
	}
	SIFT_INVARIANT(nparticipants >= 1 && nparticipants <= fz->h->max_participants,
				   "scope fused build: %d participants exceed %d slots", nparticipants, fz->h->max_participants);
	fz->h->nparticipants = nparticipants;
	fz->h->mem_budget = fuse_builder_budget(fz->h->scope[0].spec.mem_budget, fz->size, nparticipants, fz->h->nscopes);
	return true;
}

Size
sift_f2_scope_fuse_size(const SiftF2ScopeFuse *fz)
{
	return fz->size;
}

void
sift_f2_scope_fuse_share(SiftF2ScopeFuse *fz, void *at, FileSet *fs, ParallelContext *pcxt)
{
	memcpy(at, fz->h, fz->size);
	pfree(fz->h);
	fz->h = at;
	fz->fs = fs;
	sift_par_barrier_init(&fz->h->phase3);
	if (fz->h->nparticipants >= 2 && fz->h->nscopes > 0)
		sift_par_barrier_join(&fz->phase3, &fz->h->phase3, pcxt);
	fz->h->phase3_ready = false;
	fz->h->merge_nparts = 0;
	fz->h->merge_parts_dp = InvalidDsaPointer;
	for (int s = 0; s < fz->h->nscopes; s++)
	{
		fz->h->scope[s].merge_active = false;
		pg_atomic_init_u64(&fz->h->scope[s].merge_peak_bytes, 0);
	}
}

SiftF2ScopeFuse *
sift_f2_scope_fuse_attach(Relation heap, Relation index, void *at, FileSet *fs, int who)
{
	FuseHdr    *h = at;
	SiftF2ScopeFuse *fz = palloc0(sizeof(*fz));

	SIFT_INVARIANT(who >= 1 && who < h->nparticipants, "scope fused build: worker slot %d out of %d", who, h->nparticipants);
	*fz = (SiftF2ScopeFuse) {.heap = heap,.index = index,.h = h,.fs = fs,.cx = CurrentMemoryContext,
		.snap = RegisterSnapshot(GetTransactionSnapshot()),.snap_owner = CurrentResourceOwner,.who = who};
	return fz;
}

static BufFile *
obj_create(SiftF2ScopeFuse *fz, int s, int who)
{
	char		name[MAXPGPATH];

	if (fz->fs == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(fz->cx);

		fz->local[s * fz->h->max_participants + who] = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
		return fz->local[s * fz->h->max_participants + who];
	}
	sift_f2s_fuse_obj_name(name, fz->h->scope[s].ord, who);
	return BufFileCreateFileSet(fz->fs, name);
}

static BufFile *
obj_open(SiftF2ScopeFuse *fz, int s, int who)
{
	char		name[MAXPGPATH];

	if (fz->fs == NULL)
		return fz->local[s * fz->h->max_participants + who];
	sift_f2s_fuse_obj_name(name, fz->h->scope[s].ord, who);
	return BufFileOpenFileSet(fz->fs, name, O_RDONLY, false);
}

/* A shared object is closed, a local one stays open in fz->local for the merge */
static void
obj_close(SiftF2ScopeFuse *fz, BufFile *volatile *f, void (*close_file) (BufFile *volatile *))
{
	if (fz->fs != NULL)
		close_file(f);
	*f = NULL;
}

/* The config of a scope as it was decided */
void
sift_f2s_fuse_cfg(Relation index, const SiftF2Store *store, const FuseScope *fs, const SiftScopeMapMeasures *maps, SiftF2ScopeCfg *cfg)
{
	sift_f2s_cfg(index, store, fs->ord, cfg);
	cfg->nrings = fs->nrings;
	memcpy(cfg->ring_leaf, fs->ring_leaf, sizeof(cfg->ring_leaf));
	memcpy(cfg->ring_unit, fs->ring_unit, sizeof(cfg->ring_unit));
	SIFT_INVARIANT(sift_f2s_bind_maps(cfg, store, maps), "scope fused build: the map measures of the leader do not bind");
	SIFT_INVARIANT(sift_f2s_bind_lists(cfg, store, &fs->lists), "scope fused build: the list measures of the leader do not bind");
	cfg->shape.ndims = fs->spec.shape.ndims;
	cfg->shape.nrollups = fs->spec.shape.nrollups;
	cfg->shape.dim_bins = fs->spec.shape.dim_bins;
	memcpy(cfg->shape.rollup, fs->spec.shape.rollup, sizeof(cfg->shape.rollup));
	for (uint16 d = 0; d < cfg->shape.ndims; d++)
	{
		cfg->dim_desc[d] = fs->spec.dim_desc[d];
		cfg->dim_leaf[d] = fs->spec.dim_desc[d].leaf;
	}
}

static int
flush_order_cmp(const void *a, const void *b, void *arg)
{
	const FuseBuilder *wb = arg;
	uint32		ka = wb[*(const int *) a].pm.nkeys;
	uint32		kb = wb[*(const int *) b].pm.nkeys;

	return ka < kb ? -1 : ka > kb ? 1 : 0;
}

/* Lazily initializes one persistent SiftScopeBuild per scope for this participant */
static void
worker_builders_init(SiftF2ScopeFuse *fz, SiftF2Store *store)
{
	MemoryContext old;

	fz->bcx = sift_mem_allocset_create(fz->cx, "sift scope fused builders");
	sift_mem_init_sub(&fz->mem, "scope_inline", fz->bcx, false, fz->h->mem_budget * fz->h->nscopes);
	old = MemoryContextSwitchTo(fz->bcx);
	fz->wb = palloc0((sizeof(FuseBuilder) + sizeof(int)) * fz->h->nscopes);
	fz->flush_order = (int *) (fz->wb + fz->h->nscopes);
	for (int s = 0; s < fz->h->nscopes; s++)
	{
		FuseScope  *fs = &fz->h->scope[s];
		FuseBuilder *wb = &fz->wb[s];
		SiftScopeBuildSpec spec = fs->spec;

		fz->flush_order[s] = s;
		wb->pm = sift_f2s_fuse_pm_view(fz->h, fs);
		wb->maps = fs->maps;
		wb->lists = fs->lists;
		sift_f2s_fuse_cfg(fz->index, store, fs, &wb->maps, &wb->cfg);
		if (fs->dict_n > 0)
			sift_f2s_dim_plan_unpack(fs->dict_n, FUSE_AT(fz->h, fs->dict_lens_off), FUSE_AT(fz->h, fs->dict_data_off), &wb->dim_plan);
		spec.map_meas = &wb->maps;
		spec.list_meas = &wb->lists;
		spec.output = &wb->out;
		spec.em_dropped = &fs->em_dropped;
		spec.partial = true;
		spec.multi_part_ids = (fz->h->nranges > 1);
		spec.mem_budget = fz->h->mem_budget;
		spec.pool_limit = sift_scope_inline_pool_cap((uint64) sift_mem_pool_cap(fz->h->mem_budget, 8));
		spec.no_opt_streams = true;
		spec.envelope = &fz->mem;
		wb->b = sift_scope_build_begin(&spec, &wb->pm);
		sift_scope_build_ring_order(wb->b, &wb->ring_order);
		sift_f2s_dims_seed(wb->b, &wb->dim_plan);
	}
	qsort_arg(fz->flush_order, fz->h->nscopes, sizeof(int), flush_order_cmp, fz->wb);
	MemoryContextSwitchTo(old);
}

/* Feeds one written part of a range into this participant's persistent builder for scope s */
static void
fuse_feed(SiftF2ScopeFuse *fz, SiftF2Store *store, int s, int range, uint64 part_id, const SiftPartDesc *d, SiftPart *part)
{
	FuseScope  *fs = &fz->h->scope[s];
	FuseBuilder *wb = &fz->wb[s];
	SiftF2ScopeParts *p = sift_f2s_parts_new(fz->index, store, fz->heap, &wb->cfg, fz->snap, &wb->pm, 1);
	SiftScopeGranSource src;
	uint32		local_base;
	const bool	part_align = part->hdr.ngranules >= SIFT_SCOPE_PART_ALIGN_GRANS ||
		(!fs->spec.legacy_f2 && fz->h->nranges <= 8);

	local_base = sift_scope_build_add_part_owned(wb->b, d->part_gen, part->hdr.ngranules,
												 part_align ? part_id : 0);
	sift_topk_order_add(&wb->ring_order, fz->bcx, local_base, (uint32) range);
	sift_f2s_parts_add(p, d, part_id, local_base, part->hdr.ngranules)->part = part;
	p->excl_leaf = fs->excl_leaf;
	p->dim_plan = &wb->dim_plan;
	p->build = wb->b;
	src = sift_f2s_source(p);
	for (uint32 g = 0; g < part->hdr.ngranules; g++)
		sift_scope_build_on_granule(wb->b, &src, local_base + g);
}

void
sift_f2_scope_fuse_part(SiftF2ScopeFuse *fz, int range, uint64 part_id, const SiftPartDesc *d)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused part"),
				old = MemoryContextSwitchTo(cx);
	SiftF2Store *store = sift_f2_store_open(fz->index);
	SiftPart   *part = sift_part_open_desc(fz->index, d, (uint32) part_id);

	if (part->hdr.ngranules > 0)
	{
		if (fz->wb == NULL)
			worker_builders_init(fz, store);
		MemoryContextSetParent(cx, fz->bcx);
		for (int s = 0; s < fz->h->nscopes; s++)
			fuse_feed(fz, store, s, range, part_id, d, part);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* The builders of this participant released; unwind: in a PG_CATCH after sift_error_take, their files closed quietly first */
static void
builders_close(SiftF2ScopeFuse *fz, bool unwind)
{
	MemoryContext bcx = fz->bcx;
	FuseBuilder *wb = fz->wb;

	if (bcx == NULL)
		return;
	fz->bcx = NULL;
	fz->wb = NULL;
	fz->flush_order = NULL;
	for (int s = 0; unwind && wb != NULL && s < fz->h->nscopes; s++)
		sift_scope_build_abort(wb[s].b);
	sift_mem_end(&fz->mem);
	MemoryContextDelete(bcx);
}

void
sift_f2_scope_fuse_flush(SiftF2ScopeFuse *fz)
{
	if (fz->wb == NULL)
		return;
	/* Flush smaller-key scopes first so their temp spills close before larger scopes write fscope.* */
	for (int i = 0; i < fz->h->nscopes; i++)
	{
		int			s = fz->flush_order[i];
		FuseBuilder *wb = &fz->wb[s];
		MemoryContext fcx;
		MemoryContext old;
		BufFile    *volatile f = NULL;
		SiftLz4Writer lz4w;
		uint64		disk_len;

		if (wb->b == NULL)
			continue;
		fcx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused flush");
		old = MemoryContextSwitchTo(fcx);
		PG_TRY();
		{
			f = obj_create(fz, s, fz->who);
			sift_lz4w_init(&lz4w, f, fcx);
			wb->out = (SiftScopeWrite) {.append = sift_lz4w_write,.arg = &lz4w};
			sift_scope_build_end(wb->b, NULL, NULL);
			wb->b = NULL;
			wb->pm.probe->close(wb->pm.probe->arg);
			disk_len = sift_lz4w_finish(&lz4w);
			MemoryContextSwitchTo(old);
			obj_close(fz, &f, sift_buffile_close);
			pg_write_barrier();
			sift_f2s_fuse_lens(fz->h)[s * fz->h->max_participants + fz->who] = disk_len;
		}
		PG_CATCH();
		{
			ErrorData  *e = sift_error_take(old);

			obj_close(fz, &f, sift_buffile_close_unwind);
			builders_close(fz, true);
			MemoryContextDelete(fcx);
			sift_error_rethrow(e);
		}
		PG_END_TRY();
		MemoryContextDelete(fcx);
	}
	builders_close(fz, false);
}

static void
covered_close(SiftF2ScopeFuse *fz, SiftScopeMeta *m, bool meta_open, SiftLz4Reader *reader, bool reader_open, BufFile *volatile *f,
			  void (*close_file) (BufFile *volatile *))
{
	if (meta_open)
		sift_scope_meta_close(m);
	if (reader_open)
		sift_lz4r_close(reader);
	obj_close(fz, f, close_file);
}

/* Verifies that participants' SEC_SCOPE_PARTMAP entries cover every manifest part 1-to-1 (supports nparts > 1 per range) */
static bool
parts_covered(SiftF2ScopeFuse *fz, int s, SiftF2ScopeParts *p)
{
	const int	np = fz->h->nparticipants;
	const int	stride = fz->h->max_participants;
	bool	   *seen = palloc0(Max(p->n, 1));
	MemoryContext cx = CurrentMemoryContext;
	int			nseen = 0;
	bool		ok = true;

	for (int who = 0; ok && who < np; who++)
	{
		const uint64 disk_len = sift_f2s_fuse_lens(fz->h)[s * stride + who];
		BufFile    *volatile f = NULL;
		SiftLz4Reader reader = {0};
		SiftScopeMeta m = {0};
		bool		volatile reader_open = false;
		bool		volatile meta_open = false;

		if (disk_len == 0)
			continue;
		PG_TRY();
		{
			SiftScopeSection sec;

			f = obj_open(fz, s, who);
			sift_lz4r_open(&reader, f, disk_len);
			reader_open = true;
			sec = (SiftScopeSection) {.len = reader.raw_len,.read = sift_lz4r_read,.arg = &reader};
			if (!sift_scope_meta_open_range(&m, &sec, SIFT_SMETA_OPEN_LAZY_TOPK))
				ok = false;
			else
			{
				meta_open = true;
				for (uint32 j = 0; ok && j < m.hdr.nparts; j++)
				{
					SiftScopePartMapEntry pe;
					const SiftScopePartMapEntry *e = sift_scope_part_at(&m, j, &pe);
					const SiftF2ScopeSlot *slot = sift_f2s_slot_of_gen(p, e->part_gen);
					int			idx;

					if (slot == NULL || slot->ng != e->ngranules)
					{
						ok = false;
						break;
					}
					idx = (int) (slot - p->s);
					if (seen[idx])
					{
						ok = false;
						break;
					}
					seen[idx] = true;
					nseen++;
				}
			}
		}
		PG_CATCH();
		{
			ErrorData  *e = sift_error_take(cx);

			covered_close(fz, &m, meta_open, &reader, reader_open, &f, sift_buffile_close_unwind);
			sift_error_rethrow(e);
		}
		PG_END_TRY();
		covered_close(fz, &m, meta_open, &reader, reader_open, &f, sift_buffile_close);
	}
	pfree(seen);
	return ok && nseen == p->n;
}

/* The leaves of the written parts as the first phase reads them (codec_shape): an integer rises only when it leads the key order */
typedef struct PartShapes
{
	SiftF2ScopeParts *p;
	const SiftF2Store *store;
} PartShapes;

static bool
part_direct(void *arg, int leaf)
{
	return sift_f2s_leaf_direct(((PartShapes *) arg)->p, leaf);
}

static void
part_shape(void *arg, int leaf, SiftF2LeafShape *sh)
{
	const PartShapes *ps = arg;

	sift_f2s_leaf_shape(ps->p, leaf, sh);
	sh->nzones = 1;
	sh->nrise = ps->store->key_cols[0] == leaf;
}

/* The decisions the parts of the manifest give, under the rules of the first phase, are those the parts were summarized with, and every part was */
static bool
holds(SiftF2ScopeFuse *fz, SiftF2Store *store, int s, SiftF2ScopeParts *p, SiftScopePairMap *pm)
{
	const FuseScope *fs = &fz->h->scope[s];
	const uint32 fcl = fs->spec.flags & SIFT_SMETA_CLUSTERED;
	SiftF2ScopeCfg cfg;
	SiftScopeBuildSpec spec;
	PartShapes	ps = {p, store};
	const SiftF2sShapes shapes = {&ps, part_direct, part_shape};
	int16		excl;

	if (p->n == 0 || (fcl != 0 && fcl != sift_spm_cluster_auto(pm)))
		return false;
	sift_f2s_cfg(fz->index, store, fs->ord, &cfg);
	cfg.nrings = cfg.time_leaf >= 0 ? 1 : 0;
	if (!sift_f2s_bind_maps(&cfg, store, &fs->maps))
		return false;
	if (!sift_f2s_bind_lists(&cfg, store, &fs->lists))
		return false;
	sift_f2s_spec_init(fz->index, store, &cfg, fz->snap, fs->gen, &spec);
	spec.flags |= SIFT_SMETA_L2_ONLY;
	/* Keep the fused clustering decision if legal for pm; avoid discarding fused work on heuristic granule-count drift. */
	excl = sift_f2s_decide(&shapes, &cfg, store, fcl, &spec);
	p->excl_leaf = excl;
	if (sift_f2s_use_l1_meas_only(fz->index, &fs->spec.shape))
		spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
	if (excl != fs->excl_leaf || spec.flags != fs->spec.flags || spec.ntopk_rings != fs->spec.ntopk_rings ||
		spec.shape.ndsets != fs->spec.shape.ndsets || spec.dset_filter_meas != fs->spec.dset_filter_meas ||
		memcmp(spec.extra_leaf, fs->spec.extra_leaf, sizeof(spec.extra_leaf)) != 0 ||
		sift_f2s_parts_rows(p) != fs->spec.nrows || !sift_f2s_dims_hold(p, &cfg, &fs->spec))
		return false;
	return parts_covered(fz, s, p);
}

bool
sift_f2s_fuse_holds(SiftF2ScopeFuse *fz, SiftF2Store *store, int s, SiftF2ScopeParts *p, SiftScopePairMap *pm)
{
	return holds(fz, store, s, p, pm);
}

/* The objects the participants wrote for scope s, gone once its summary is joined: the next scope's merge runs without them */
static void
objs_drop(SiftF2ScopeFuse *fz, int s)
{
	for (int who = 0; who < fz->h->nparticipants; who++)
	{
		BufFile   **local = &fz->local[s * fz->h->max_participants + who];
		char		name[MAXPGPATH];

		if (fz->fs != NULL)
		{
			sift_f2s_fuse_obj_name(name, fz->h->scope[s].ord, who);
			BufFileDeleteFileSet(fz->fs, name, true);
		}
		else
			sift_buffile_close(local);
	}
}

/* The objects of scope s joined into spec->output: stitched from the Phase 3 shards when they cover these parts, else merged serially in manifest order */
static void
merge_objects(SiftF2ScopeFuse *fz, int s, const SiftScopePartMapEntry *parts, const uint64 *part_ids, uint32 nparts, SiftScopePairMap *pm, const FuseParSrcs *srcs,
			  SiftScopeBuildSpec *spec)
{
	FuseScope  *fs = &fz->h->scope[s];
	MemoryContext mcx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused merge");
	MemoryContext old = MemoryContextSwitchTo(mcx);
	uint64		peak = 0;
	SiftScopeMergeJob job = {.spec = spec,.pm = pm,.parts = parts,.part_ids = part_ids,.nparts = nparts,.src = srcs->src,.nsrc = (uint32) srcs->nsrc,.peak_bytes = &peak};

	if (fz->sfs != NULL && fz->dsa != NULL && fz->h->phase3_ready && fs->merge_active && fz->h->merge_parts_dp != InvalidDsaPointer &&
		fz->h->merge_nparts == nparts && (uint32) srcs->nsrc == fs->merge_plan.nsrc &&
		memcmp(parts, dsa_get_address(fz->dsa, fz->h->merge_parts_dp), (Size) nparts * sizeof(SiftScopePartMapEntry)) == 0)
	{
		char		prefix[32];

		sift_f2s_fuse_shard_prefix(prefix, sizeof(prefix), fs->ord);
		sift_scope_par_merge_finish(&job, &fs->merge_plan, fz->sfs, prefix, NULL);
		peak = Max(peak, pg_atomic_read_u64(&fs->merge_peak_bytes));
	}
	else
		sift_scope_merge(&job, NULL);
	peak = Max(peak, (uint64) MemoryContextMemAllocated(mcx, true));
	MemoryContextSwitchTo(old);
	MemoryContextDelete(mcx);
	sift_f2_scope_refreshes.fused_sources = Max(sift_f2_scope_refreshes.fused_sources, srcs->nsrc);
	sift_f2_scope_refreshes.merge_peak_bytes = Max(sift_f2_scope_refreshes.merge_peak_bytes, (int64) peak);
}

/* The summary of scope s, written: the objects of the participants are deleted before it is packed into the relation */
static SiftManifestScopeRef
merge_scope(SiftF2ScopeFuse *fz, int s, SiftF2ScopeParts *p, SiftScopePairMap *pm, bool prebuilt)
{
	FuseScope  *fs = &fz->h->scope[s];
	SiftScopePartMapEntry *parts = palloc(sizeof(SiftScopePartMapEntry) * p->n);
	uint64	   *part_ids = palloc(sizeof(uint64) * p->n);
	SiftGenMap	gm;
	FuseParSrcs srcs = {0};
	ScopeObjectOutput out = {0};
	SiftScopeWrite output = {.append = sift_f2s_obj_append,.arg = &out};
	SiftScopeBuildSpec spec = fs->spec;
	SiftScopeMapMeasures maps = fs->maps;
	SiftScopeListMeasures lists = fs->lists;
	SiftManifestScopeRef ref;
	MemoryContext cx = CurrentMemoryContext;

	sift_phase_visit(sift_resource_id(scope_refresh_part_local, merge_scope_visits, count));
	for (int i = 0; i < p->n; i++)
	{
		parts[i] = (SiftScopePartMapEntry) {p->s[i].part_gen, p->s[i].base, p->s[i].ng};
		part_ids[i] = p->s[i].part_id;
	}
	sift_f2s_fuse_parts_gen_map(parts, (uint32) p->n, &gm);
	spec.map_meas = &maps;
	spec.list_meas = &lists;
	spec.output = &output;
	PG_TRY();
	{
		sift_f2s_fuse_srcs_open(fz->h, s, fz->fs, fz->local, parts, (uint32) p->n, &gm, &srcs);
		SIFT_INVARIANT(srcs.nsrc > 0, "scope fused build: no participant produced a summary for scope %d", fs->ord);
		sift_f2s_obj_init(&out, sift_f2s_obj_limit());
		merge_objects(fz, s, parts, sift_parts_allow_part_align(parts, part_ids, (uint32) p->n) ? part_ids : NULL,
					  (uint32) p->n, pm, &srcs, &spec);
		sift_f2s_fuse_srcs_close(&srcs, sift_buffile_close);
		objs_drop(fz, s);
		ref = sift_f2s_write_object(&(SiftScopeStorage) {fz->index, fz->index}, fs->ord, &out, fs->gen, pm->nkeys, fs->spec.flags, NULL, NULL, prebuilt, NULL, sift_maint_step_bytes());
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_f2s_fuse_srcs_close(&srcs, sift_buffile_close_unwind);
		sift_scpool_close_unwind(&out.pool);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	return ref;
}

/* The parts of the manifest as scope s of the header reads them, in the current context */
static SiftF2ScopeParts *
manifest_parts(SiftF2ScopeFuse *fz, SiftF2Store *store, const SiftManifestRead *mr, int s, uint8 flags, SiftF2ScopeCfg *cfg, SiftScopePairMap *pm)
{
	SiftF2ScopeParts *p;

	*pm = sift_f2s_fuse_pm_view(fz->h, &fz->h->scope[s]);
	pm->from_btree &= !(flags & SIFT_SCOPEREF_PREBUILT);
	sift_f2s_fuse_cfg(fz->index, store, &fz->h->scope[s], &fz->h->scope[s].maps, cfg);
	p = sift_f2s_parts_new(fz->index, store, fz->heap, cfg, fz->snap, pm, sift_f2s_parts_in_manifest(mr));
	sift_f2s_parts_of_manifest(p, mr, SIFT_SMETA_L2_ONLY);
	return p;
}

/* The scopes of the header whose decisions hold on the parts of the manifest, a bit each; the objects of the others are dropped */
static uint32
scopes_holding(SiftF2ScopeFuse *fz, SiftF2Store *store, const SiftManifestRead *mr, uint8 flags)
{
	uint32		held = 0;

	for (int s = 0; s < fz->h->nscopes; s++)
	{
		MemoryContext scx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused check");
		MemoryContext prev = MemoryContextSwitchTo(scx);
		SiftF2ScopeCfg cfg;
		SiftScopePairMap pm;

		if (mr->n > 0)
		{
			if (holds(fz, store, s, manifest_parts(fz, store, mr, s, flags, &cfg, &pm), &pm))
				held |= 1u << s;
			pm.probe->close(pm.probe->arg);
		}
		MemoryContextSwitchTo(prev);
		MemoryContextDelete(scx);
		if ((held & (1u << s)) == 0)
		{
			objs_drop(fz, s);
			sift_f2_scope_refreshes.fused_declined++;
		}
	}
	return held;
}

uint32
sift_f2_scope_fuse_finish(SiftF2ScopeFuse *fz, uint8 flags)
{
	MemoryContext cx;
	MemoryContext old;
	SiftF2Store *store;
	SiftManifestRead mr;
	SiftManifestScopeRef *refs;
	int			nrefs = 0;
	uint32		held,
				fused = 0;

	sift_f2_scope_fuse_flush(fz);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused summaries");
	old = MemoryContextSwitchTo(cx);
	store = sift_f2_store_open(fz->index);
	mr = sift_f2_settled_manifest(fz->index, &store->spec);
	refs = palloc(sizeof(SiftManifestScopeRef) * fz->h->nscopes);
	held = scopes_holding(fz, store, &mr, flags);
	if (held != 0)
	{
		sift_f2_scope_refreshes.fused_sources = 0;
		sift_f2_scope_refreshes.merge_peak_bytes = 0;
	}
	PG_TRY();
	{
		for (int s = 0; s < fz->h->nscopes; s++)
		{
			MemoryContext scx;
			MemoryContext prev;
			SiftF2ScopeCfg cfg;
			SiftScopePairMap pm;
			SiftF2ScopeParts *p;

			if ((held & (1u << s)) == 0)
				continue;
			scx = sift_mem_allocset_create(cx, "sift scope fused one");
			prev = MemoryContextSwitchTo(scx);
			p = manifest_parts(fz, store, &mr, s, flags, &cfg, &pm);
			if (nrefs > 0)
				SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_NEXT);
			refs[nrefs] = merge_scope(fz, s, p, &pm, (flags & SIFT_SCOPEREF_PREBUILT) != 0);
			pm.probe->close(pm.probe->arg);
			refs[nrefs++].flags = flags;
			fused |= 1u << fz->h->scope[s].ord;
			MemoryContextSwitchTo(prev);
			MemoryContextDelete(scx);
		}
		(void) sift_f2s_commit_scopes(fz->index, refs, nrefs, NULL);
	}
	PG_CATCH();
	{
		sift_fsm_note_orphans(&fz->index->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_f2_scope_refreshes.fused += nrefs;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return fused;
}

static void
fuse_close(SiftF2ScopeFuse *fz, bool unwind)
{
	sift_phase_visit(sift_resource_id(scope_build_project, fuse_close_visits, count));
	sift_par_barrier_leave(&fz->phase3);
	builders_close(fz, unwind);
	for (int i = 0; fz->fs == NULL && i < fz->h->nscopes * fz->h->max_participants; i++)
		(unwind ? sift_buffile_close_unwind : sift_buffile_close) (&fz->local[i]);
	for (int i = 0; i < fz->nowned; i++)
		sift_spm_free(fz->owned[i]);
	UnregisterSnapshotFromOwner(fz->snap, fz->snap_owner);
}

void
sift_f2_scope_fuse_end(SiftF2ScopeFuse *fz)
{
	fuse_close(fz, false);
}

void
sift_f2_scope_fuse_abort(SiftF2ScopeFuse *fz)
{
	fuse_close(fz, true);
}
