/*
 * col/f2/scope/build_fused.c - the summaries of an index written with its parts: each participant of the build summarizes a part as soon as it wrote it, while its
 * granules are in cache, so the build of the summaries reads no part again when the index is done.
 *
 * What a summary needs before its first granule is decided up front: the pairs are read, and map measures, dimensions, rollups, rings, and the leaf of the
 * excluded rows are chosen from the first phase of the build (SiftBuildSharedCodecs: exact row/non-null counts, bounded dict frequencies, bounded integer
 * cardinalities, key-presence flags, and variant-exception flags) and the clustering from the pairs (a scope clustered when the member leads the key order).
 * Each part gets an object of its own, its granules numbered from 0. Once the parts are in the manifest the leader verifies that those decisions hold on the
 * written parts; when they do, the objects of the parts are joined in the order of the manifest (sift_scope_merge) and published; else (e.g. Phase 1 dict
 * overflow, coded members, or probed pairs) the summaries are built after the parts by the participants of a parallel build.
 */
#include "postgres.h"

#include "common/int.h"
#include "storage/buffile.h"
#include "storage/fd.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "col/f2/build/p1_summary.h"
#include "col/f2/scope/scope.h"
#include "core/memtrack.h"

#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/lz4file.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/scope/mem.h"

#define FUSE_DICT_CAP	SIFT_F2S_DIM_CELL_BUDGET
#define FUSE_DICT_BYTES (SIFT_F2S_DIM_CELL_BUDGET * SIFT_F2S_DIM_STR_MAX)

typedef struct FuseScope
{
	int			ord;
	int			nrings;
	int			ring_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int64		ring_unit[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int			excl_leaf;
	uint64		gen;
	SiftScopeMapMeasures maps;
	SiftScopeBuildSpec spec;	/* no pointers: the map measures, bin cuts, output, scratch and em_dropped are the builder's */
	uint32		em_dropped;		/* atomic flag: any participant dropped sparse entity_month */
	uint32		dict_n;
	uint16		dict_off[FUSE_DICT_CAP + 1];
	char		dict_data[FUSE_DICT_BYTES];
	uint32		pm_nkeys;
	uint32		pm_nmembers;
	uint64		pm_npairs;
	bool		pm_from_btree;
	Size		keys_off;
	Size		members_off;
	Size		offsets_off;
	Size		ords_off;
} FuseScope;

/* The decisions and pairs of every scope, and what each range wrote: one block, in shared memory for the participants of a parallel build */
typedef struct FuseHdr
{
	int			nscopes;
	int			nranges;
	uint64		mem_budget;		/* of the builder of one part */
	Size		lens_off;		/* uint64 [scope * nranges + range]: the bytes of the object of the part of the range */
	Size		gens_off;		/* uint64 [range]: the part the range wrote (0: none) */
	FuseScope	scope[FLEXIBLE_ARRAY_MEMBER];
} FuseHdr;

struct SiftF2ScopeFuse
{
	Relation	heap;
	Relation	index;
	FuseHdr    *h;
	Size		size;
	FileSet    *fs;				/* the objects of a parallel build, by name; NULL: in local[] */
	BufFile   **local;
	MemoryContext cx;			/* where local[] lives: the build's */
	Snapshot	snap;
};

#define AT(h, off)	((void *) ((char *) (h) + (off)))

static uint64 *
lens_of(const SiftF2ScopeFuse *fz)
{
	return AT(fz->h, fz->h->lens_off);
}

static uint64 *
gens_of(const SiftF2ScopeFuse *fz)
{
	return AT(fz->h, fz->h->gens_off);
}

static SiftScopePairMap
pm_view(FuseHdr *h, const FuseScope *s)
{
	return (SiftScopePairMap) {.nmembers = s->pm_nmembers,.npairs = s->pm_npairs,.nkeys = s->pm_nkeys,.member_ids = AT(h, s->members_off),
	.offsets = AT(h, s->offsets_off),.key_ordinals = AT(h, s->ords_off),.scope_keys = AT(h, s->keys_off),
	.from_btree = s->pm_from_btree};
}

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
	if ((*pm)->probe != NULL)
		return false;
	sift_f2s_spec_init(index, store, cfg, snap, sift_manifest_new_gen(index, 1), spec);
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
fuse_header_size(int n, int nranges, SiftScopePairMap *const *pm, Size *out)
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
		if (!fuse_add_bytes(&size, (Size) pm[i]->nkeys, sizeof(int64)) ||
			!fuse_add_bytes(&size, (Size) pm[i]->nmembers, sizeof(int64)) ||
			!fuse_add_bytes(&size, (Size) pm[i]->nmembers + 1, sizeof(uint64)) ||
			!fuse_add_bytes(&size, (Size) pm[i]->npairs, sizeof(uint32)))
			return false;
	}
	if (!fuse_add_bytes(&size, (Size) n * (Size) nranges, sizeof(uint64)) ||
		!fuse_add_bytes(&size, (Size) nranges, sizeof(uint64)))
		return false;
	*out = size;
	return true;
}

SiftF2ScopeFuse *
sift_f2_scope_fuse_begin(Relation heap, Relation index, int nranges)
{
	SiftF2Store *store = sift_f2_store_open(index);
	const int	nscope = sift_f2s_nscopes(store);
	Snapshot	snap;
	SiftF2ScopeCfg cfg;
	SiftScopeBuildSpec *spec = palloc(sizeof(SiftScopeBuildSpec) * Max(nscope, 1));
	SiftScopePairMap **pm = palloc0(sizeof(SiftScopePairMap *) * Max(nscope, 1));
	int		   *ord = palloc(sizeof(int) * Max(nscope, 1));
	int			n = 0;
	Size		size;
	SiftF2ScopeFuse *fz;
	FuseHdr    *h;

	if (sift_f2s_is_table(store) || nranges < 2 || temp_file_limit == 0)
		return NULL;
	snap = RegisterSnapshot(GetLatestSnapshot());
	for (int s = 0; s < nscope; s++)
	{
		if (!sift_f2s_supported(index, store, s))
			continue;
		if (!prepare(heap, index, store, s, snap, &cfg, &spec[n], &pm[n]))
		{
			for (int i = 0; i < n; i++)
				sift_spm_free(pm[i]);
			UnregisterSnapshot(snap);
			sift_f2_scope_refreshes.fused_declined++;
			return NULL;
		}
		ord[n++] = s;
	}
	if (n == 0)
	{
		UnregisterSnapshot(snap);
		return NULL;
	}
	if (!fuse_header_size(n, nranges, pm, &size))
	{
		for (int i = 0; i < n; i++)
			sift_spm_free(pm[i]);
		UnregisterSnapshot(snap);
		sift_f2_scope_refreshes.fused_declined++;
		return NULL;
	}
	/* check-memory: allow fused build header holds pair maps of all scopes */
	h = MemoryContextAllocHuge(CurrentMemoryContext, size);
	memset(h, 0, size);
	*h = (FuseHdr) {.nscopes = n,.nranges = nranges};
	size = MAXALIGN(offsetof(FuseHdr, scope) + sizeof(FuseScope) * n);
	for (int i = 0; i < n; i++)
	{
		FuseScope  *fs = &h->scope[i];

		*fs = (FuseScope) {.ord = ord[i],.excl_leaf = -1,.gen = spec[i].meta_epoch,.spec = spec[i],.pm_nkeys = pm[i]->nkeys,.pm_nmembers = pm[i]->nmembers,.pm_npairs = pm[i]->npairs,
			.pm_from_btree = pm[i]->from_btree};
		fs->spec.map_meas = NULL;
		fs->spec.shape.bin_cut = NULL;
		fs->spec.output = fs->spec.scratch = NULL;
		fs->keys_off = size;
		memcpy(AT(h, size), pm[i]->scope_keys, sizeof(int64) * pm[i]->nkeys);
		size += MAXALIGN(sizeof(int64) * pm[i]->nkeys);
		fs->members_off = size;
		memcpy(AT(h, size), pm[i]->member_ids, sizeof(int64) * pm[i]->nmembers);
		size += MAXALIGN(sizeof(int64) * pm[i]->nmembers);
		fs->offsets_off = size;
		memcpy(AT(h, size), pm[i]->offsets, sizeof(uint64) * ((Size) pm[i]->nmembers + 1));
		size += MAXALIGN(sizeof(uint64) * ((Size) pm[i]->nmembers + 1));
		fs->ords_off = size;
		memcpy(AT(h, size), pm[i]->key_ordinals, sizeof(uint32) * pm[i]->npairs);
		size += MAXALIGN(sizeof(uint32) * pm[i]->npairs);
		sift_spm_free(pm[i]);
	}
	h->lens_off = size;
	size += MAXALIGN(sizeof(uint64) * n * nranges);
	h->gens_off = size;
	size += MAXALIGN(sizeof(uint64) * nranges);
	fz = palloc0(sizeof(*fz));
	*fz = (SiftF2ScopeFuse) {.heap = heap,.index = index,.h = h,.size = size,.snap = snap,.cx = CurrentMemoryContext};
	fz->local = palloc0(sizeof(BufFile *) * n * nranges);
	return fz;
}

static bool
pack_dim_plan(FuseScope *fs, const SiftScopeDimPlan *plan)
{
	uint32		off = 0;

	fs->dict_n = 0;
	fs->dict_off[0] = 0;
	if (plan->ndict > FUSE_DICT_CAP)
		return false;
	for (uint32 k = 0; k < plan->ndict; k++)
	{
		if (off + plan->dict_len[k] > FUSE_DICT_BYTES)
			return false;
		if (plan->dict_len[k] > 0)
			memcpy(fs->dict_data + off, plan->dict_str[k], plan->dict_len[k]);
		off += plan->dict_len[k];
		fs->dict_off[k + 1] = (uint16) off;
	}
	fs->dict_n = plan->ndict;
	return true;
}

static void
unpack_dim_plan(const FuseScope *fs, SiftScopeDimPlan *plan, char **str_buf, uint32 *len_buf)
{
	plan->ndict = fs->dict_n;
	plan->dict_str = fs->dict_n > 0 ? str_buf : NULL;
	plan->dict_len = fs->dict_n > 0 ? len_buf : NULL;
	for (uint32 k = 0; k < fs->dict_n; k++)
	{
		str_buf[k] = (char *) (fs->dict_data + fs->dict_off[k]);
		len_buf[k] = (uint32) (fs->dict_off[k + 1] - fs->dict_off[k]);
	}
}

bool
sift_f2_scope_fuse_decide(SiftF2ScopeFuse *fz, const SiftBuildSharedCodecs *codecs, int nparticipants)
{
	SiftF2Store *store = sift_f2_store_open(fz->index);
	CodecShapes cs = {codecs, store};
	const SiftF2sShapes shapes = {&cs, codec_direct, codec_shape};
	MemoryContext dcx;
	MemoryContext old;
	bool		ok = true;

	if (codecs->non_null == NULL || codecs->scope_cols == NULL || codecs->ncols != store->ncols)
	{
		sift_f2_scope_refreshes.fused_declined++;
		return false;
	}
	dcx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused decide");
	old = MemoryContextSwitchTo(dcx);
	for (int s = 0; s < fz->h->nscopes; s++)
	{
		FuseScope  *fs = &fz->h->scope[s];
		SiftScopePairMap pm = pm_view(fz->h, fs);
		SiftF2ScopeCfg cfg;
		SiftScopeDimPlan dim_plan = {0};

		sift_f2s_cfg(fz->index, store, fs->ord, &cfg);
		cfg.nrings = cfg.time_leaf >= 0 ? 1 : 0;
		if (!sift_f2s_maps_from_p1(store, codecs, &cfg, &fs->maps))
		{
			ok = false;
			break;
		}
		fs->excl_leaf = sift_f2s_decide(&shapes, &cfg, store, store->key_cols[0] == cfg.member_leaf ? sift_spm_cluster_auto(&pm) : 0, &fs->spec);
		if (!sift_f2s_dims_from_p1(store, codecs, &cfg, fs->excl_leaf, &fs->spec, &dim_plan) ||
			!pack_dim_plan(fs, &dim_plan))
		{
			ok = false;
			break;
		}
		fs->spec.map_meas = NULL;
		fs->spec.shape.bin_cut = NULL;
		fs->spec.output = fs->spec.scratch = NULL;
		fs->spec.em_dropped = NULL;
		fs->em_dropped = 0;
		fs->nrings = cfg.nrings;
		memcpy(fs->ring_leaf, cfg.ring_leaf, sizeof(fs->ring_leaf));
		memcpy(fs->ring_unit, cfg.ring_unit, sizeof(fs->ring_unit));
		fs->spec.nrows = codecs->total_rows;
		MemoryContextReset(dcx);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(dcx);
	if (!ok)
	{
		sift_f2_scope_refreshes.fused_declined++;
		return false;
	}
	fz->h->mem_budget = Max(fz->h->scope[0].spec.mem_budget / 2 / Max(nparticipants, 1), (uint64) BLCKSZ * 16);
	return true;
}

Size
sift_f2_scope_fuse_size(const SiftF2ScopeFuse *fz)
{
	return fz->size;
}

void
sift_f2_scope_fuse_share(SiftF2ScopeFuse *fz, void *at, FileSet *fs)
{
	memcpy(at, fz->h, fz->size);
	pfree(fz->h);
	fz->h = at;
	fz->fs = fs;
}

SiftF2ScopeFuse *
sift_f2_scope_fuse_attach(Relation heap, Relation index, void *at, FileSet *fs)
{
	SiftF2ScopeFuse *fz = palloc0(sizeof(*fz));

	*fz = (SiftF2ScopeFuse) {.heap = heap,.index = index,.h = at,.fs = fs,.snap = RegisterSnapshot(GetTransactionSnapshot())};
	return fz;
}

static void
obj_name(char *name, int ord, int range)
{
	snprintf(name, MAXPGPATH, "fscope.%d.%d", ord, range);
}

static BufFile *
obj_create(SiftF2ScopeFuse *fz, int s, int range)
{
	char		name[MAXPGPATH];

	if (fz->fs == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(fz->cx);

		fz->local[s * fz->h->nranges + range] = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
		return fz->local[s * fz->h->nranges + range];
	}
	obj_name(name, fz->h->scope[s].ord, range);
	return BufFileCreateFileSet(fz->fs, name);
}

static BufFile *
obj_open(SiftF2ScopeFuse *fz, int s, int range)
{
	char		name[MAXPGPATH];

	if (fz->fs == NULL)
		return fz->local[s * fz->h->nranges + range];
	obj_name(name, fz->h->scope[s].ord, range);
	return BufFileOpenFileSet(fz->fs, name, O_RDONLY, false);
}

static void
obj_close(SiftF2ScopeFuse *fz, BufFile *f)
{
	if (fz->fs != NULL)
		BufFileClose(f);
}

/* The config of a scope as it was decided */
static void
fused_cfg(const SiftF2ScopeFuse *fz, const SiftF2Store *store, const FuseScope *fs, SiftF2ScopeCfg *cfg)
{
	sift_f2s_cfg(fz->index, store, fs->ord, cfg);
	cfg->nrings = fs->nrings;
	memcpy(cfg->ring_leaf, fs->ring_leaf, sizeof(cfg->ring_leaf));
	memcpy(cfg->ring_unit, fs->ring_unit, sizeof(cfg->ring_unit));
	SIFT_INVARIANT(sift_f2s_bind_maps(cfg, store, &fs->maps), "scope fused build: the map measures of the leader do not bind");
	cfg->shape.ndims = fs->spec.shape.ndims;
	cfg->shape.nrollups = fs->spec.shape.nrollups;
	memcpy(cfg->shape.rollup, fs->spec.shape.rollup, sizeof(cfg->shape.rollup));
	for (uint16 d = 0; d < cfg->shape.ndims; d++)
	{
		cfg->dim_desc[d] = fs->spec.dim_desc[d];
		cfg->dim_leaf[d] = fs->spec.dim_desc[d].leaf;
	}
}

/* One part summarized for scope s: its granules numbered from 0 */
static uint64
fuse_one(SiftF2ScopeFuse *fz, SiftF2Store *store, int s, int range, uint64 part_id, const SiftPartDesc *d, SiftPart *part)
{
	FuseScope  *fs = &fz->h->scope[s];
	SiftScopePairMap pm = pm_view(fz->h, fs);
	SiftScopeBuildSpec spec = fs->spec;
	SiftScopeMapMeasures maps = fs->maps;
	BufFile    *f = obj_create(fz, s, range);
	SiftLz4Writer lz4w;
	SiftScopeWrite out = {.append = sift_lz4w_write,.arg = &lz4w};
	SiftF2ScopeCfg cfg;
	SiftScopeDimPlan dim_plan = {0};
	char	   *dstr[FUSE_DICT_CAP];
	uint32		dlen[FUSE_DICT_CAP];
	SiftF2ScopeParts *p;
	SiftScopeGranSource src;
	SiftScopeBuild *b;
	uint64		disk_len;

	sift_lz4w_init(&lz4w, f);
	fused_cfg(fz, store, fs, &cfg);
	unpack_dim_plan(fs, &dim_plan, dstr, dlen);
	p = sift_f2s_parts_new(fz->index, store, fz->heap, &cfg, fz->snap, &pm, 1);
	sift_f2s_parts_add(p, d, part_id, 0, part->hdr.ngranules)->part = part;
	p->excl_leaf = fs->excl_leaf;
	p->dim_plan = &dim_plan;
	src = sift_f2s_source(p);
	spec.map_meas = &maps;
	spec.shape.bin_cut = cfg.shape.bin_cut;
	spec.output = &out;
	spec.em_dropped = &fs->em_dropped;
	spec.mem_budget = fz->h->mem_budget;
	spec.pool_limit = Max(fz->h->mem_budget / 8, (uint64) BLCKSZ);
	b = sift_scope_build_begin(&spec, &pm);
	sift_f2s_dims_seed(b, &dim_plan);
	(void) sift_scope_build_add_part(b, d->part_gen, part->hdr.ngranules);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, NULL, NULL);
	disk_len = sift_lz4w_finish(&lz4w);
	obj_close(fz, f);
	return disk_len;
}

void
sift_f2_scope_fuse_part(SiftF2ScopeFuse *fz, int range, uint64 part_id, const SiftPartDesc *d)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused part"),
				old = MemoryContextSwitchTo(cx);
	SiftF2Store *store = sift_f2_store_open(fz->index);
	SiftPart   *part = sift_part_open_desc(fz->index, d, (uint32) part_id);

	for (int s = 0; s < fz->h->nscopes && part->hdr.ngranules > 0; s++)
		lens_of(fz)[s * fz->h->nranges + range] = fuse_one(fz, store, s, range, part_id, d, part);
	pg_write_barrier();
	gens_of(fz)[range] = d->part_gen;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* The range whose part is gen, -1 for a part the build did not summarize */
static int
range_of(const SiftF2ScopeFuse *fz, uint64 gen)
{
	for (int r = 0; r < fz->h->nranges; r++)
		if (gens_of(fz)[r] == gen)
			return r;
	return -1;
}

/* The decisions the parts of the manifest give are those the parts were summarized with, and every part was */
static bool
holds(SiftF2ScopeFuse *fz, SiftF2Store *store, const FuseScope *fs, SiftF2ScopeParts *p, SiftScopePairMap *pm)
{
	SiftF2ScopeCfg cfg;
	SiftScopeBuildSpec spec;
	SiftF2sShapes shapes = sift_f2s_parts_shapes(p);
	int16		excl;

	sift_f2s_cfg(fz->index, store, fs->ord, &cfg);
	cfg.nrings = cfg.time_leaf >= 0 ? 1 : 0;
	if (!sift_f2s_bind_maps(&cfg, store, &fs->maps))
		return false;
	sift_f2s_spec_init(fz->index, store, &cfg, fz->snap, fs->gen, &spec);
	excl = sift_f2s_decide(&shapes, &cfg, store, sift_f2s_clustering(p, pm), &spec);
	p->excl_leaf = excl;
	if (excl != fs->excl_leaf || spec.flags != fs->spec.flags || spec.ntopk_rings != fs->spec.ntopk_rings ||
		memcmp(spec.extra_leaf, fs->spec.extra_leaf, sizeof(spec.extra_leaf)) != 0 ||
		sift_f2s_parts_rows(p) != fs->spec.nrows || !sift_f2s_dims_hold(p, &cfg, &fs->spec))
		return false;
	for (int i = 0; i < p->n; i++)
		if (range_of(fz, p->s[i].part_gen) < 0)
			return false;
	return true;
}

/* The summary of scope s: the objects of its parts joined in the order of the manifest */
static SiftManifestScopeRef
merge_scope(SiftF2ScopeFuse *fz, int s, SiftF2ScopeParts *p, SiftScopePairMap *pm)
{
	const FuseScope *fs = &fz->h->scope[s];
	SiftScopeMeta *metas = palloc0(sizeof(SiftScopeMeta) * p->n);
	SiftScopeMergeSrc *src = palloc(sizeof(SiftScopeMergeSrc) * p->n);
	BufFile   **files = palloc(sizeof(BufFile *) * p->n);
	SiftLz4Reader *readers = palloc0(sizeof(SiftLz4Reader) * p->n);
	SiftScopePartMapEntry *parts = palloc(sizeof(SiftScopePartMapEntry) * p->n);
	ScopeObjectOutput out;
	SiftScopeWrite output = {.append = sift_f2s_obj_append,.arg = &out};
	SiftScopeBuildSpec spec = fs->spec;
	SiftScopeMapMeasures maps = fs->maps;
	SiftManifestScopeRef ref;

	for (int i = 0; i < p->n; i++)
	{
		const int	r = range_of(fz, p->s[i].part_gen);
		SiftScopeSection sec;

		files[i] = obj_open(fz, s, r);
		sift_lz4r_open(&readers[i], files[i], lens_of(fz)[s * fz->h->nranges + r]);
		sec = (SiftScopeSection) {.len = readers[i].raw_len,.read = sift_lz4r_read,.arg = &readers[i]};
		SIFT_INVARIANT(sift_scope_meta_open_range(&metas[i], &sec, 0), "scope fused build: the object of part %llu does not open", (unsigned long long) p->s[i].part_gen);
		src[i] = (SiftScopeMergeSrc) {&metas[i], p->s[i].base};
		parts[i] = (SiftScopePartMapEntry) {p->s[i].part_gen, p->s[i].base, p->s[i].ng};
	}
	sift_f2s_obj_init(&out, sift_f2s_obj_limit());
	spec.map_meas = &maps;
	spec.output = &output;
	sift_scope_merge(&(SiftScopeMergeJob) {.spec = &spec,.pm = pm,.parts = parts,.nparts = (uint32) p->n,.src = src,.nsrc = (uint32) p->n}, NULL);
	for (int i = 0; i < p->n; i++)
	{
		sift_scope_meta_close(&metas[i]);
		sift_lz4r_close(&readers[i]);
		obj_close(fz, files[i]);
	}
	ref = sift_f2s_write_object(fz->index, fs->ord, &out, output.len, fs->gen, pm->nkeys, NULL, NULL);
	return ref;
}

bool
sift_f2_scope_fuse_finish(SiftF2ScopeFuse *fz, uint8 flags)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused summaries"),
				old = MemoryContextSwitchTo(cx);
	SiftF2Store *store = sift_f2_store_open(fz->index);
	SiftManifestRead mr = sift_f2_settled_manifest(fz->index, &store->spec);
	const int	n = fz->h->nscopes;
	SiftF2ScopeParts **p = palloc(sizeof(SiftF2ScopeParts *) * n);
	SiftScopePairMap *pm = palloc(sizeof(SiftScopePairMap) * n);
	SiftManifestScopeRef *refs = palloc(sizeof(SiftManifestScopeRef) * n);
	bool		ok = mr.n > 0;

	for (int s = 0; ok && s < n; s++)
	{
		SiftF2ScopeCfg cfg;

		fused_cfg(fz, store, &fz->h->scope[s], &cfg);
		pm[s] = pm_view(fz->h, &fz->h->scope[s]);
		pm[s].from_btree &= !(flags & SIFT_SCOPEREF_PREBUILT);
		p[s] = sift_f2s_parts_new(fz->index, store, fz->heap, &cfg, fz->snap, &pm[s], sift_f2s_parts_in_manifest(&mr));
		sift_f2s_parts_of_manifest(p[s], &mr);
		ok = holds(fz, store, &fz->h->scope[s], p[s], &pm[s]);
	}
	for (int s = 0; ok && s < n; s++)
	{
		refs[s] = merge_scope(fz, s, p[s], &pm[s]);
		refs[s].flags = flags;
	}
	if (ok)
	{
		sift_f2s_commit_scopes(fz->index, &mr, refs, n);
		sift_f2_scope_refreshes.fused++;
	}
	else
		sift_f2_scope_refreshes.fused_declined++;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return ok;
}

void
sift_f2_scope_fuse_end(SiftF2ScopeFuse *fz)
{
	for (int i = 0; fz->fs == NULL && i < fz->h->nscopes * fz->h->nranges; i++)
		if (fz->local[i] != NULL)
			BufFileClose(fz->local[i]);
	UnregisterSnapshot(fz->snap);
}
