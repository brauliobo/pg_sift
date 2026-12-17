/*
 * col/f2/scope/build_fused_par.c - Phase 3 parallel scope merge barrier for fused
 * ranged index builds: after Layer A parts are staged and per-participant fscope.*
 * summaries are flushed, the leader validates holds() of each scope and plans key-range shards
 * for those that hold from RANGE_OUT_OF(sh) in DSA, all participants merge shards concurrently into
 * SharedFileSet fmshard.<ord>.*, and the leader stitches them in fuse_finish().
 */
#include "postgres.h"

#include "miscadmin.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"
#include "utils/memutils.h"
#include "utils/wait_event.h"

#include "col/f2/build/par.h"
#include "col/f2/scope/build_fused_int.h"
#include "core/errctx.h"
#include "core/f2/gate.h"
#include "core/memtrack.h"
#include "core/tempfile.h"

static void
atomic_max_u64(pg_atomic_uint64 *dst, uint64 val)
{
	uint64		cur = pg_atomic_read_u64(dst);

	while (val > cur && !pg_atomic_compare_exchange_u64(dst, &cur, val))
		;
}

void
sift_f2s_fuse_parts_gen_map(const SiftScopePartMapEntry *parts, uint32 nparts, SiftGenMap *gm)
{
	sift_f2s_gen_map_init(gm, Max(nparts, 1));
	for (uint32 i = 0; i < nparts; i++)
		if (parts[i].part_gen != 0)
			sift_f2s_gen_map_put(gm, parts[i].part_gen, i);
}

static int
part_gidx_map_cmp(const void *a, const void *b)
{
	const SiftPartGidxMap *x = a,
			   *y = b;

	return x->local_base < y->local_base ? -1 : x->local_base > y->local_base ? 1 : 0;
}

/* Maps a participant's local SEC_SCOPE_PARTMAP granule ranges to manifest global granule indices */
void
sift_f2s_fuse_build_part_map(const SiftScopeMeta *m, const SiftScopePartMapEntry *parts,
							 uint32 nparts, const SiftGenMap *gm, SiftScopeMergeSrc *out)
{
	const uint32 np = m->hdr.nparts;
	SiftPartGidxMap *map;
	uint32		shift0 = 0;
	bool		contig = true;

	*out = (SiftScopeMergeSrc) {.meta = m};
	if (np == 0)
		return;
	map = palloc(sizeof(*map) * np);
	for (uint32 j = 0; j < np; j++)
	{
		SiftScopePartMapEntry pe;
		const SiftScopePartMapEntry *e = sift_scope_part_at(m, j, &pe);
		uint32		idx = 0;
		bool		found = e->part_gen != 0 && sift_f2s_gen_map_find(gm, e->part_gen, &idx) && idx < nparts;

		SIFT_INVARIANT(found && parts[idx].ngranules == e->ngranules,
					   "scope fused build: part %llu (%u granules) missing from manifest",
					   (unsigned long long) e->part_gen, e->ngranules);
		map[j] = (SiftPartGidxMap) {
			.local_base = e->base_granule_idx,
			.ngranules = e->ngranules,
			.global_base = parts[idx].base_granule_idx
		};
		if (parts[idx].base_granule_idx < e->base_granule_idx)
			contig = false;
		else if (j == 0)
			shift0 = parts[idx].base_granule_idx - e->base_granule_idx;
		else if (parts[idx].base_granule_idx - e->base_granule_idx != shift0)
			contig = false;
	}
	if (contig)
	{
		pfree(map);
		out->gidx_shift = shift0;
	}
	else
	{
		qsort(map, np, sizeof(*map), part_gidx_map_cmp);
		out->part_gidx_map = map;
		out->npart_gidx_map = np;
	}
}

void
sift_f2s_fuse_srcs_open(const FuseHdr *h, int s, FileSet *fs, BufFile *const *local,
						const SiftScopePartMapEntry *parts, uint32 nparts,
						const SiftGenMap *gm, FuseParSrcs *out)
{
	const int	np = h->nparticipants;
	const int	stride = h->max_participants;
	const uint64 *lens = sift_f2s_fuse_lens(h);

	memset(out, 0, sizeof(*out));
	out->files = palloc0(sizeof(BufFile *) * np);
	out->readers = palloc0(sizeof(SiftLz4Reader) * np);
	out->metas = palloc0(sizeof(SiftScopeMeta) * np);
	out->src = palloc0(sizeof(SiftScopeMergeSrc) * np);
	out->reader_open = palloc0(sizeof(bool) * np);
	out->meta_open = palloc0(sizeof(bool) * np);
	out->owns_files = (fs != NULL);

	for (int who = 0; who < np; who++)
	{
		const uint64 disk_len = lens[s * stride + who];
		SiftScopeSection sec;
		int			i;

		if (disk_len == 0)
			continue;
		i = out->nsrc;
		if (fs != NULL)
		{
			char		name[MAXPGPATH];

			sift_f2s_fuse_obj_name(name, h->scope[s].ord, who);
			out->files[i] = BufFileOpenFileSet(fs, name, O_RDONLY, false);
		}
		else
			out->files[i] = local[s * stride + who];
		out->nsrc = i + 1;
		sift_lz4r_open(&out->readers[i], out->files[i], disk_len);
		out->reader_open[i] = true;
		sec = (SiftScopeSection) {.len = out->readers[i].raw_len,.read = sift_lz4r_read,.arg = &out->readers[i]};
		SIFT_INVARIANT(sift_scope_meta_open_range(&out->metas[i], &sec, 0),
					   "scope fused build: the object of participant %d does not open", who);
		out->meta_open[i] = true;
		sift_f2s_fuse_build_part_map(&out->metas[i], parts, nparts, gm, &out->src[i]);
	}
}

void
sift_f2s_fuse_srcs_close(FuseParSrcs *srcs, void (*close_file) (BufFile *volatile *))
{
	for (int i = 0; i < srcs->nsrc; i++)
	{
		if (srcs->src != NULL && srcs->src[i].part_gidx_map != NULL)
		{
			pfree((void *) srcs->src[i].part_gidx_map);
			srcs->src[i].part_gidx_map = NULL;
		}
		if (srcs->meta_open != NULL && srcs->meta_open[i])
		{
			sift_scope_meta_close(&srcs->metas[i]);
			srcs->meta_open[i] = false;
		}
		if (srcs->reader_open != NULL && srcs->reader_open[i])
		{
			sift_lz4r_close(&srcs->readers[i]);
			srcs->reader_open[i] = false;
		}
		if (srcs->owns_files && srcs->files != NULL)
			close_file(&srcs->files[i]);
	}
	srcs->nsrc = 0;
}

/* Builds SiftF2ScopeParts in the exact manifest order sift_f2_build_commit_ranged() will commit */
static SiftF2ScopeParts *
parts_from_ranges(SiftF2ScopeFuse *fz, SiftF2Store *store, const SiftF2ScopeCfg *cfg,
				  SiftScopePairMap *pm, dsa_area *dsa,
				  const SiftF2BuildRange *ranges, const SiftF2BuildRangeOut *range_out,
				  int nranges)
{
	int			npart_est = 0;
	SiftF2ScopeParts *p;
	uint32		base = 0;

	for (int r = 0; r < nranges; r++)
		if (range_out[r].has_part)
			npart_est += range_out[r].nparts > 0 ? range_out[r].nparts : 1;
	p = sift_f2s_parts_new(fz->index, store, fz->heap, cfg, fz->snap, pm, npart_est);
	for (int r = 0; r < nranges; r++)
	{
		int			np;
		const SiftPartDesc *descs;

		if (!range_out[r].has_part)
			continue;
		np = range_out[r].nparts > 0 ? range_out[r].nparts : 1;
		descs = (np > 1 && range_out[r].parts_dp != InvalidDsaPointer)
			? (const SiftPartDesc *) dsa_get_address(dsa, range_out[r].parts_dp)
			: &range_out[r].desc;
		for (int k = 0; k < np; k++)
		{
			SiftPart   *part = sift_part_open_desc(fz->index, &descs[k], (uint32) ranges[r].id);
			SiftF2ScopeSlot *slot;

			if (part->hdr.ngranules == 0)
				continue;
			slot = sift_f2s_parts_add(p, &descs[k], ranges[r].id, base, part->hdr.ngranules);
			slot->part = part;
			base += part->hdr.ngranules;
		}
	}
	return p;
}

static int
count_scope_sources(const FuseHdr *h, int s)
{
	const uint64 *lens = sift_f2s_fuse_lens(h);
	int			nsrc = 0;

	for (int who = 0; who < h->nparticipants; who++)
		if (lens[s * h->max_participants + who] > 0)
			nsrc++;
	return nsrc;
}

/* Leader-only planning step between Barrier 1 and Barrier 2 */
static void
par_plan_scopes(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa,
				const SiftF2BuildRange *ranges, const SiftF2BuildRangeOut *range_out,
				int nranges, bool concurrent)
{
	FuseHdr    *h = fz->h;
	MemoryContext plcx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused par plan");
	MemoryContext old = MemoryContextSwitchTo(plcx);
	SiftF2Store *store = sift_f2_store_open(fz->index);
	SiftScopePartMapEntry *planned = NULL;
	uint32		nplanned = 0;
	uint32		held = 0;

	for (int s = 0; s < h->nscopes; s++)
	{
		MemoryContext scx = sift_mem_allocset_create(plcx, "sift scope fused par check");
		MemoryContext prev = MemoryContextSwitchTo(scx);
		SiftF2ScopeCfg cfg;
		SiftScopePairMap pm = sift_f2s_fuse_pm_view(h, &h->scope[s]);
		SiftF2ScopeParts *p;

		sift_f2s_fuse_cfg(fz->index, store, &h->scope[s], &h->scope[s].maps, &cfg);
		pm.from_btree &= !concurrent;
		p = parts_from_ranges(fz, store, &cfg, &pm, dsa, ranges, range_out, nranges);
		if (sift_f2s_fuse_holds(fz, store, s, p, &pm))
			held |= 1u << s;
		pm.probe->close(pm.probe->arg);
		if (held != 0 && planned == NULL && p->n > 0)
		{
			MemoryContextSwitchTo(plcx);
			nplanned = (uint32) p->n;
			planned = palloc(sizeof(SiftScopePartMapEntry) * nplanned);
			for (int i = 0; i < p->n; i++)
				planned[i] = (SiftScopePartMapEntry) {p->s[i].part_gen, p->s[i].base, p->s[i].ng};
		}
		MemoryContextSwitchTo(prev);
		MemoryContextDelete(scx);
	}

	if (nplanned > 0)
	{
		SiftGenMap	gm;

		h->merge_parts_dp = dsa_allocate(dsa, (Size) nplanned * sizeof(SiftScopePartMapEntry));
		memcpy(dsa_get_address(dsa, h->merge_parts_dp), planned,
			   (Size) nplanned * sizeof(SiftScopePartMapEntry));
		h->merge_nparts = nplanned;
		sift_f2s_fuse_parts_gen_map(planned, nplanned, &gm);

		for (int s = 0; s < h->nscopes; s++)
		{
			FuseScope  *fs = &h->scope[s];
			int			nsrc_est = count_scope_sources(h, s);
			MemoryContext scx;
			MemoryContext prev;
			FuseParSrcs srcs = {0};

			fs->merge_active = false;
			if ((held & (1u << s)) == 0 || nsrc_est == 0 || nsrc_est > SIFT_SCOPE_PAR_MERGE_MAX_SRC)
				continue;
			scx = sift_mem_allocset_create(plcx, "sift scope fused par plan one");
			prev = MemoryContextSwitchTo(scx);
			PG_TRY();
			{
				SiftScopeBuildSpec spec = fs->spec;
				SiftScopeMapMeasures maps = fs->maps;
				SiftScopePairMap pm = sift_f2s_fuse_pm_view(h, fs);
				SiftScopeMergeJob job;

				pm.from_btree &= !concurrent;
				sift_f2s_fuse_srcs_open(h, s, &sfs->fs, NULL, planned, nplanned, &gm, &srcs);
				spec.map_meas = &maps;
				spec.output = NULL;
				job = (SiftScopeMergeJob) {
					.spec = &spec,
					.pm = &pm,
					.parts = planned,
					.nparts = nplanned,
					.src = srcs.src,
					.nsrc = (uint32) srcs.nsrc
				};
				fs->merge_active = sift_scope_par_merge_plan(&job, h->nparticipants, &fs->merge_plan);
				pm.probe->close(pm.probe->arg);
				if (fs->merge_active)
					ereport(DEBUG1,
							(errmsg("sift scope fused parallel merge: scope %d, participants=%d, sources=%d, items=%u",
									fs->ord, h->nparticipants, srcs.nsrc, fs->merge_plan.nitems)));
			}
			PG_CATCH();
			{
				ErrorData  *e = sift_error_take(prev);

				sift_f2s_fuse_srcs_close(&srcs, sift_buffile_close_unwind);
				sift_error_rethrow(e);
			}
			PG_END_TRY();
			sift_f2s_fuse_srcs_close(&srcs, sift_buffile_close);
			MemoryContextSwitchTo(prev);
			MemoryContextDelete(scx);
		}
		h->phase3_ready = true;
	}

	MemoryContextSwitchTo(old);
	MemoryContextDelete(plcx);
}

/* Executed by all participants (leader + workers) between Barrier 2 and Barrier 3 */
static void
par_run_scopes(FuseHdr *h, SharedFileSet *sfs, dsa_area *dsa)
{
	MemoryContext pcx;
	MemoryContext old;
	const SiftScopePartMapEntry *parts;
	SiftGenMap	gm;

	if (!h->phase3_ready || h->merge_nparts == 0 || h->merge_parts_dp == InvalidDsaPointer)
		return;
	pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope fused par run");
	old = MemoryContextSwitchTo(pcx);
	parts = (const SiftScopePartMapEntry *) dsa_get_address(dsa, h->merge_parts_dp);
	sift_f2s_fuse_parts_gen_map(parts, h->merge_nparts, &gm);

	for (int s = 0; s < h->nscopes; s++)
	{
		FuseScope  *fs = &h->scope[s];
		MemoryContext scx;
		MemoryContext prev;
		FuseParSrcs srcs = {0};
		uint64		peak = 0;

		if (!fs->merge_active)
			continue;
		scx = sift_mem_allocset_exact_create(pcx, "sift scope fused par worker");
		prev = MemoryContextSwitchTo(scx);
		PG_TRY();
		{
			SiftScopeBuildSpec spec = fs->spec;
			SiftScopeMapMeasures maps = fs->maps;
			SiftScopePairMap pm = sift_f2s_fuse_pm_view(h, fs);
			SiftScopePoolBudget pb = {.limit = h->mem_budget, .live_cx = scx};
			SiftMemTracker mem;
			SiftScopeMergeJob job;
			char		prefix[32];

			sift_mem_init_sub(&mem, "scope_fused_par_merge", scx, false, h->mem_budget);
			sift_f2s_fuse_srcs_open(h, s, &sfs->fs, NULL, parts, h->merge_nparts, &gm, &srcs);
			spec.map_meas = &maps;
			spec.output = NULL;
			spec.mem_budget = h->mem_budget;
			spec.pool_limit = sift_scope_inline_pool_cap((uint64) sift_mem_pool_cap(h->mem_budget, 8));
			spec.pool_budget = &pb;
			job = (SiftScopeMergeJob) {
				.spec = &spec,
				.pm = &pm,
				.parts = parts,
				.nparts = h->merge_nparts,
				.src = srcs.src,
				.nsrc = (uint32) srcs.nsrc,
				.peak_bytes = &peak
			};
			sift_f2s_fuse_shard_prefix(prefix, sizeof(prefix), fs->ord);
			sift_scope_par_merge_worker(&job, &fs->merge_plan, sfs, prefix, NULL);
			pm.probe->close(pm.probe->arg);
			peak = Max(peak, (uint64) sift_mem_used(&mem));
			sift_mem_end(&mem);
			atomic_max_u64(&fs->merge_peak_bytes, peak);
		}
		PG_CATCH();
		{
			ErrorData  *e = sift_error_take(prev);

			sift_f2s_fuse_srcs_close(&srcs, sift_buffile_close_unwind);
			sift_error_rethrow(e);
		}
		PG_END_TRY();
		sift_f2s_fuse_srcs_close(&srcs, sift_buffile_close);
		MemoryContextSwitchTo(prev);
		sift_mem_delete_release(scx);
	}

	MemoryContextSwitchTo(old);
	MemoryContextDelete(pcx);
}

void
sift_f2_scope_fuse_par_leader(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa,
							  const SiftF2BuildRange *ranges, const SiftF2BuildRangeOut *range_out,
							  int nranges, bool concurrent)
{
	FuseHdr    *h = fz->h;

	fz->sfs = sfs;
	fz->dsa = dsa;
	if (h->nparticipants < 2 || h->nscopes <= 0)
		return;
	PG_TRY();
	{
		sift_par_barrier_await(&fz->phase3, h->nparticipants, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		sift_par_barrier_lead(&fz->phase3, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);
		par_plan_scopes(fz, sfs, dsa, ranges, range_out, nranges, concurrent);
		sift_par_barrier_lead(&fz->phase3, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		par_run_scopes(h, sfs, dsa);
		sift_par_barrier_lead(&fz->phase3, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		sift_par_barrier_finish(&fz->phase3);
	}
	PG_FINALLY();
	{
		ConditionVariableCancelSleep();
		sift_par_barrier_leave(&fz->phase3);
	}
	PG_END_TRY();
}

void
sift_f2_scope_fuse_par_worker(void *fuse_shm, SharedFileSet *sfs, dsa_area *dsa)
{
	FuseHdr    *h = (FuseHdr *) fuse_shm;
	SiftParMember phase3;

	if (h->nparticipants < 2 || h->nscopes <= 0)
		return;
	sift_par_barrier_join(&phase3, &h->phase3, NULL);
	PG_TRY();
	{
		if (sift_par_barrier_arrive(&phase3, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN) &&
			sift_par_barrier_arrive(&phase3, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN))
		{
			par_run_scopes(h, sfs, dsa);
			(void) sift_par_barrier_arrive(&phase3, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		}
		sift_par_barrier_finish(&phase3);
	}
	PG_FINALLY();
	{
		ConditionVariableCancelSleep();
		sift_par_barrier_leave(&phase3);
	}
	PG_END_TRY();
}

void
sift_f2_scope_fuse_par_cleanup(void *fuse_shm, dsa_area *dsa)
{
	FuseHdr    *h = (FuseHdr *) fuse_shm;

	if (h != NULL && h->merge_parts_dp != InvalidDsaPointer)
	{
		dsa_free(dsa, h->merge_parts_dp);
		h->merge_parts_dp = InvalidDsaPointer;
		h->merge_nparts = 0;
	}
}
