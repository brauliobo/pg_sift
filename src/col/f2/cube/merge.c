/*
 * col/f2/cube/merge.c - the object of a build whose granules several builders summarized: the participants of a parallel build (each over the parts it claimed,
 * numbering granules as the whole build does) or the parts of an index build, each summarized while it was written (numbering its own granules from 0).
 *
 * The sources share the spec, the pair map and the dictionary (seeded alike), and hold disjoint granules. A key that one source holds is copied as bytes; a key that several hold is joined
 * from their nodes (join.c): its cubes are the sums of theirs, its ring the newest rows of their rings at the depth of the build, its month map theirs with
 * the ordinals of their granules where their nodes now are. The level-0 slices of each source follow those of the one before, the routes of the entities and
 * the per-entity months are the union of the sources'.
 */
/* check-memory: allow-allocs small per-source cursor arrays follow participant count of one merge */
#include "core/host.h"
#include "storage/fd.h"

#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/wire.h"
#include "core/errctx.h"
#include "core/tempfile.h"

/* What the writer of an object decides from its size, not from the spec */
#define LAYOUT_FLAGS	(SIFT_SMETA_TOPK_WIDE | SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64 | SIFT_SMETA_DICT64 | SIFT_SMETA_ENTITY_MONTH)

static inline void
merge_sample_peak(const SiftScopeMergeJob *job, MemoryContext root_cx)
{
	if (job->mem != NULL)
		(void) sift_mem_used(job->mem);
	if (job->peak_bytes != NULL)
	{
		uint64		cur = (uint64) MemoryContextMemAllocated(root_cx, true);

		if (cur > *job->peak_bytes)
			*job->peak_bytes = cur;
	}
}

typedef struct MergeL0
{
	SiftScopePool pool;
	SiftScopePool entries_pool;
	uint32		n;
} MergeL0;

/* The slices of every source, each source's after the ones before; base[s]: the number of the first slice of source s */
static void
merge_slices(const SiftScopeMergeJob *job, uint64 pool_limit, uint32 *base, MergeL0 *l0)
{
	uint64		total = 0;
	uint64		ent_limit = temp_file_limit == 0 ? (uint64) (MaxAllocSize / 2) - 1 :
		Min(pool_limit, (uint64) SIFT_EMIT_STREAM_POOL_CAP);

	for (uint32 s = 0; s < job->nsrc; s++)
		total += job->src[s].meta->hdr.nl0_slices;
	if (total >= SIFT_SCOPE_INLINE_SCAN)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("scope summary has %llu level-0 slices", (unsigned long long) total),
						errhint("Use fewer keys per member or cluster the scope.")));
	sift_scpool_init(&l0->pool, CurrentMemoryContext, pool_limit);
	sift_scpool_init(&l0->entries_pool, CurrentMemoryContext, ent_limit);
	l0->n = 0;
	for (uint32 s = 0; s < job->nsrc; s++)
	{
		const SiftScopeMeta *m = job->src[s].meta;

		base[s] = l0->n;
		for (uint32 i = 0; i < m->hdr.nl0_slices; i++)
		{
			SiftScopeL0SliceEntry e = *sift_scope_slice_at(m, i, &(SiftScopeL0SliceEntry) {0});

			sift_scpool_append_section(&l0->pool, &m->l0, sift_scope_l0_cube_off(m, i, &e), e.cube_len);
			e.cube_off = (uint32) (l0->pool.len - e.cube_len);
			e.global_granule_idx = sift_src_map_gidx(job->src[s].part_gidx_map, job->src[s].npart_gidx_map,
													 job->src[s].gidx_shift, e.global_granule_idx);
			sift_scpool_append(&l0->entries_pool, &e, sizeof(e));
			l0->n++;
		}
	}
}

static SiftScopeGranRef
sliced_ref(void *arg, SiftScopeGranRef ref)
{
	if (SIFT_SCOPE_REF_SLICED(ref.slice_id))
		ref.slice_id += *(const uint32 *) arg;
	return ref;
}

static uint32
find_first_root_ge(const SiftScopeMeta *m, int64 target)
{
	uint32		lo = 0,
				hi = m->hdr.nkeys;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftScopeL2Root rbuf;
		const SiftScopeL2Root *r = sift_scope_root_at(m, mid, &rbuf);

		if (r->scope_key < target)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

/* The first ordinal at or after the cursors that a source holds: the keys no source holds are not visited */
static uint32
next_held(const SiftScopeMergeJob *job, const uint32 *cursor, SiftScopeL2Root *rbuf)
{
	uint32		next = UINT32_MAX;

	for (uint32 s = 0; s < job->nsrc; s++)
	{
		const SiftScopeMeta *m = job->src[s].meta;
		int32		ord;

		if (cursor[s] >= m->hdr.nkeys)
			continue;
		ord = sift_spm_key_ordinal(job->pm, sift_scope_root_at(m, cursor[s], &rbuf[s])->scope_key);
		SIFT_INVARIANT(ord >= 0, "scope merge: source %u has a key the pair map does not hold", s);
		next = Min(next, (uint32) ord);
	}
	return next;
}

/* Streams keys [key_lo, key_hi) of the pair map that any source holds, one key and one L1 node at a time in a reset key_cx */
void
sift_scope_merge_key_range(const SiftScopeMergeJob *job, const uint32 *slice_base,
						   const uint32 *depth, uint32 nrings, bool wide,
						   uint32 key_lo, uint32 key_hi, SiftEmitStream *st, MemoryContext root_cx)
{
	SiftJoinSrc *js = palloc0(sizeof(SiftJoinSrc) * job->nsrc);
	SiftScopeL2Root *rbuf = palloc(sizeof(SiftScopeL2Root) * job->nsrc);
	uint32	   *cursor = palloc0(sizeof(uint32) * job->nsrc);
	MemoryContext key_cx = sift_mem_allocset_create(CurrentMemoryContext, "scope merge key");

	if (key_lo < key_hi && key_lo > 0)
	{
		const int64 start_key = job->pm->scope_keys[key_lo];

		for (uint32 s = 0; s < job->nsrc; s++)
			cursor[s] = find_first_root_ge(job->src[s].meta, start_key);
	}
	for (uint32 o = key_lo; o < key_hi; o++)
	{
		int64		key;
		uint32		nhave = 0,
					only = 0;

		CHECK_FOR_INTERRUPTS();
		o = Max(o, next_held(job, cursor, rbuf));
		if (o >= key_hi)
			break;
		key = job->pm->scope_keys[o];
		for (uint32 s = 0; s < job->nsrc; s++)
		{
			const SiftScopeMeta *m = job->src[s].meta;
			const SiftScopeL2Root *r = cursor[s] < m->hdr.nkeys ? sift_scope_root_at(m, cursor[s], &rbuf[s]) : NULL;

			js[s] = (SiftJoinSrc) {.meta = m,.root_ord = cursor[s],.gidx_shift = job->src[s].gidx_shift,
				.part_gidx_map = job->src[s].part_gidx_map,.npart_gidx_map = job->src[s].npart_gidx_map,
				.slice_base = slice_base[s]};
			if (r == NULL || r->scope_key != key)
				continue;
			js[s].root = r;
			only = s;
			nhave++;
		}
		if (nhave > 0)
		{
			MemoryContext old = MemoryContextSwitchTo(key_cx);

			if (nhave == 1 && js[only].gidx_shift == 0 && js[only].part_gidx_map == NULL &&
				(job->run || !sift_join_key_has_coalescible(js[only].meta, js[only].root)))
			{
				sift_join_rec_copy_stream(st, js[only].meta, cursor[only], js[only].root,
										  js[only].slice_base != 0 ? sliced_ref : NULL,
										  (void *) &js[only].slice_base);
			}
			else
				(void) sift_join_key_stream(st, job->spec, key, js, job->nsrc, depth,
											nrings, job->ring_order, wide, !job->run, job->runs, NULL, NULL);
			if ((o & 63) == 0 || o + 1 == key_hi)
				merge_sample_peak(job, root_cx);
			MemoryContextSwitchTo(old);
			MemoryContextReset(key_cx);
		}
		for (uint32 s = 0; s < job->nsrc; s++)
			cursor[s] += js[s].root != NULL;
	}
	if (key_lo == 0 && key_hi == job->pm->nkeys)
	{
		for (uint32 s = 0; s < job->nsrc; s++)
			SIFT_INVARIANT(cursor[s] == job->src[s].meta->hdr.nkeys,
						   "scope merge: source %u has a key the pair map does not order (%u of %u)",
						   s, cursor[s], job->src[s].meta->hdr.nkeys);
	}
	else if (key_lo < key_hi)
	{
		const int64 end_key = job->pm->scope_keys[key_hi - 1];

		for (uint32 s = 0; s < job->nsrc; s++)
		{
			const SiftScopeMeta *m = job->src[s].meta;

			if (key_hi == job->pm->nkeys)
				SIFT_INVARIANT(cursor[s] == m->hdr.nkeys,
							   "scope merge: source %u has a key past pair map (%u of %u)",
							   s, cursor[s], m->hdr.nkeys);
			else if (cursor[s] < m->hdr.nkeys)
				SIFT_INVARIANT(sift_scope_root_at(m, cursor[s], &rbuf[s])->scope_key > end_key,
							   "scope merge: source %u has a key the pair map does not order", s);
		}
	}
	MemoryContextDelete(key_cx);
	pfree(js);
	pfree(rbuf);
	pfree(cursor);
}

static void
merge_keys_serial(const SiftScopeMergeJob *job, const uint32 *slice_base,
				  bool wide, SiftEmitStream *st, MemoryContext root_cx, void *arg)
{
	const SiftScopeMeta *m0 = job->src[0].meta;
	uint32		depth[SIFT_SCOPE_TOPK_RINGS_CAP];

	(void) arg;
	for (uint32 r = 0; r < m0->ntopk_rings; r++)
		depth[r] = sift_scope_ring_depth(job->spec, job->pm->nkeys, r);
	sift_scope_merge_key_range(job, slice_base, depth, m0->ntopk_rings, wide,
							   0, job->pm->nkeys, st, root_cx);
}

/* The per-entity months of every source merged in one k-way heap pass */
static SiftScopeSection
merge_entity_months(const SiftScopeMergeJob *job, SiftScopePool *pool, uint64 pool_limit)
{
	SiftScopeSection *secs = palloc(sizeof(SiftScopeSection) * job->nsrc);
	uint32		nsecs = 0;
	SiftScopeSection res = {0};

	for (uint32 s = 0; s < job->nsrc; s++)
		if (job->src[s].meta->entity_month.len > 0)
			secs[nsecs++] = job->src[s].meta->entity_month;
	if (nsecs == 1)
		res = secs[0];
	else if (nsecs > 1)
	{
		SiftScopeWrite em_wr = {.append = sift_scpool_write_cb, .arg = pool};

		sift_scpool_init(pool, CurrentMemoryContext, pool_limit);
		sift_em_merge_sections(secs, nsecs, &em_wr);
		res = sift_scpool_section(pool);
	}
	pfree(secs);
	return res;
}

/* The strings of a dictionary section */
static uint32
dict_count(const SiftScopeSection *dict)
{
	uint32		n = 0;

	if (dict->len >= sizeof(n))
		sift_scope_bytes_read(dict, 0, sizeof(n), &n);
	return n;
}

/* The merged months stand for enough rows each, as one build of all of them decides (sift_em_begin): each source saw only its own entities */
static bool
entity_months_kept(const SiftScopeSection *sec, uint64 nrows)
{
	if (nrows == 0 || sec->len == 0)
		return true;
	return sift_em_nentries(sec) <= nrows / SIFT_ENT_MONTH_MIN_ROWS;
}

/* The object of the sources up to the per-key work of keys_fn: the merged slices go out (and their pools close) before it, the per-entity months after it */
static void
merge_with_pools(const SiftScopeMergeJob *job, StringInfo out, SiftScopeMergeKeysFn keys_fn, void *arg, MergeL0 *l0, SiftScopePool *em_pool,
				 SiftEmitStream *volatile *stp)
{
	const SiftScopeMeta *m0 = job->src[0].meta;
	const uint32 total = job->nparts == 0 ? 0 : job->parts[job->nparts - 1].base_granule_idx + job->parts[job->nparts - 1].ngranules;
	uint64		pool_limit = job->spec->pool_limit != 0 ? job->spec->pool_limit :
		sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1));
	uint32	   *slice_base = palloc(sizeof(uint32) * job->nsrc);
	SiftScopeSection *routes = palloc(sizeof(SiftScopeSection) * job->nsrc);
	SiftEmit	em;
	SiftEmitStream *st;
	uint32		nroutes = 0;
	bool		all_em = true;

	MemoryContext root_cx = CurrentMemoryContext;
	MemoryContext out_cx = job->out_cx != NULL ? job->out_cx : root_cx;

	if (job->peak_bytes != NULL)
		*job->peak_bytes = 0;
	for (uint32 s = 0; s < job->nsrc; s++)
	{
		SIFT_INVARIANT(job->src[s].meta->ntopk_rings == m0->ntopk_rings && ((job->src[s].meta->hdr.flags ^ m0->hdr.flags) & ~LAYOUT_FLAGS) == 0,
					   "scope merge: source %u has another shape (flags %x, %x)", s, job->src[s].meta->hdr.flags, m0->hdr.flags);
		SIFT_INVARIANT(job->dict != NULL ? dict_count(&job->src[s].meta->dict) <= job->dict->n : sift_scope_sections_equal(&job->src[s].meta->dict, &m0->dict),
					   "scope merge: source %u has another dictionary", s);
		if (!(job->src[s].meta->hdr.flags & SIFT_SMETA_ENTITY_MONTH))
			all_em = false;
		if (job->src[s].meta->ent_route.len > 0)
			routes[nroutes++] = job->src[s].meta->ent_route;
	}
	merge_slices(job, pool_limit, slice_base, l0);

	memset(&em, 0, sizeof(em));
	em.hdr = m0->hdr;
	em.hdr.nparts = job->nparts;
	em.hdr.total_granules = total;
	em.hdr.max_part_gen = 0;
	for (uint32 i = 0; i < job->nparts; i++)
		em.hdr.max_part_gen = Max(em.hdr.max_part_gen, job->parts[i].part_gen);
	em.hdr.schema_hash = job->spec->schema_hash;
	em.hdr.meta_epoch = job->spec->meta_epoch;
	memcpy(em.hdr.stamps, job->spec->stamps, sizeof(em.hdr.stamps));
	em.map_meas = &m0->map_meas;
	em.base_bins = m0->has_base_bins ? &m0->base_bins : NULL;
	em.list_meas = &m0->list_meas;
	em.dim_desc = m0->dim_desc;
	em.ndims_meta = m0->ndims_meta;
	em.rollup_def = m0->rollup_def;
	em.nrollups_meta = m0->nrollups_meta;
	em.parts = job->parts;
	em.pairs = job->run ? NULL : job->pm;
	em.l0 = sift_scpool_section(&l0->pool);
	em.l0_entries = NULL;
	em.l0_entries_sec = sift_scpool_section(&l0->entries_pool);
	em.l0_nentries = l0->n;
	if (job->dict != NULL)
		em.dict_src = job->dict;
	else
		em.dict = m0->dict;
	em.route_union = routes;
	em.route_nunion = nroutes;

	MemoryContextSwitchTo(out_cx);
	st = *stp = sift_emit_stream_begin(out, job->spec->output, &em, pool_limit, root_cx);
	MemoryContextSwitchTo(root_cx);
	sift_emit_stream_set_peak(st, root_cx, job->peak_bytes);
	merge_sample_peak(job, root_cx);
	/* SEC_SCOPE_L0_SLICE is already emitted; release L0 pools before per-key work */
	sift_scpool_close(&l0->pool);
	sift_scpool_close(&l0->entries_pool);
	em.l0 = (SiftScopeSection) {0};
	em.l0_entries = NULL;
	em.l0_entries_sec = (SiftScopeSection) {0};

	keys_fn(job, slice_base, total > SIFT_TOPK_COMPACT_GRANS, st, root_cx, arg);

	if (all_em)
		em.entity_month = merge_entity_months(job, em_pool, pool_limit);
	if (!all_em || !entity_months_kept(&em.entity_month, job->spec->nrows))
	{
		em.entity_month = (SiftScopeSection) {0};
		em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
	}
	merge_sample_peak(job, root_cx);
	MemoryContextSwitchTo(out_cx);
	sift_emit_stream_finish(st, &em);
	MemoryContextSwitchTo(root_cx);
	*stp = NULL;
	pfree(slice_base);
	pfree(routes);
}

void
sift_scope_merge_with(const SiftScopeMergeJob *job, StringInfo out, SiftScopeMergeKeysFn keys_fn, void *arg)
{
	MemoryContext cx = CurrentMemoryContext;
	MergeL0    *l0 = palloc0(sizeof(MergeL0));
	SiftScopePool *em_pool = palloc0(sizeof(SiftScopePool));
	SiftEmitStream *volatile st = NULL;

	PG_TRY();
	{
		merge_with_pools(job, out, keys_fn, arg, l0, em_pool, &st);
		sift_scpool_close(&l0->pool);
		sift_scpool_close(&l0->entries_pool);
		sift_scpool_close(em_pool);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_emit_stream_abort(st);
		sift_scpool_close_unwind(&l0->pool);
		sift_scpool_close_unwind(&l0->entries_pool);
		sift_scpool_close_unwind(em_pool);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	pfree(l0);
	pfree(em_pool);
}

void
sift_scope_merge(const SiftScopeMergeJob *job, StringInfo out)
{
	sift_scope_merge_with(job, out, merge_keys_serial, NULL);
}
