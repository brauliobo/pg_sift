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
#include "core/progress.h"
#include "core/bounds.h"
#include "storage/fd.h"

#include "core/bounds.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/list_cube.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/wire.h"
#include "core/errctx.h"
#include "core/tempfile.h"

/* What the writer of an object decides from its size, not from the spec */
#define LAYOUT_FLAGS	(SIFT_SMETA_TOPK_WIDE | SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64 | SIFT_SMETA_DICT64 | SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS | SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3 | SIFT_SMETA_LIST_CUBE)

static inline void
merge_sample_peak(const SiftScopeMergeJob *job, MemoryContext root_cx)
{
	if (job->peak_bytes != NULL)
	{
		uint64		cur = (uint64) MemoryContextMemAllocated(root_cx, true);

		if (cur > *job->peak_bytes)
			*job->peak_bytes = cur;
	}
}

typedef struct MergeL0
{
	const SiftScopeMergeJob *job;
	uint32		n;
	uint32		source;
	uint32		first;
	uint64		cur_off;
} MergeL0;

/* The emitter consumes consecutive batches, starting again at zero for a wide offset table. */
static void
merge_entries(void *arg, uint64 off, uint64 len, void *dst)
{
	MergeL0    *l0 = arg;
	SiftScopeL0SliceEntry *e = dst;
	uint32		pos = off / sizeof(*e);

	sift_phase_visit(sift_resource_id(scope_build_merge, merge_entries_visits, count));
	if (pos == 0)
	{
		l0->source = l0->first = 0;
		l0->cur_off = 0;
	}
	while (len > 0)
	{
		const SiftScopeMergeSrc *src = &l0->job->src[l0->source];
		const SiftScopeMeta *m = src->meta;
		uint32		i = pos - l0->first;
		uint32		take = Min(len / sizeof(*e), m->hdr.nl0_slices - i);

		if (take == 0)
		{
			l0->first = pos;
			l0->source++;
			continue;
		}
		sift_scope_bytes_read(&m->l0, m->slices_off + (uint64) i * sizeof(*e), take * sizeof(*e), e);
		for (uint32 j = 0; j < take; j++)
		{
			if (e[j].cube_len > 0)
			{
				e[j].cube_off = (uint32) l0->cur_off;
				l0->cur_off += e[j].cube_len;
			}
			else
				e[j].cube_off = 0;
			e[j].global_granule_idx = sift_src_map_gidx(src->part_gidx_map, src->npart_gidx_map,
													  src->gidx_shift, e[j].global_granule_idx);
		}
		pos += take;
		e += take;
		len -= take * sizeof(*e);
		if (i + take == m->hdr.nl0_slices)
		{
			l0->first = pos;
			l0->source++;
		}
	}
}

static void
merge_slices(const SiftScopeMergeJob *job, SiftScopeWrite *out, uint32 *base, MergeL0 *l0)
{
	sift_phase_visit(sift_resource_id(scope_build_merge, merge_slices_visits, count));
	l0->job = job;
	for (uint32 s = 0; s < job->nsrc; s++)
	{
		const SiftScopeMeta *m = job->src[s].meta;
		uint64		total = (uint64) l0->n + m->hdr.nl0_slices;
		uint64		start = 0,
					bytes = 0;

		if (total >= SIFT_SCOPE_INLINE_SCAN)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("scope summary has %llu level-0 slices", (unsigned long long) total),
							errhint("Use fewer keys per member or cluster the scope.")));
		base[s] = l0->n;
		l0->n = (uint32) total;
		for (uint32 pos = 0; pos < m->hdr.nl0_slices;)
		{
			SiftScopeL0SliceEntry batch[64];
			uint32		hi[64];
			uint32		take = Min(lengthof(batch), m->hdr.nl0_slices - pos);

			CHECK_FOR_INTERRUPTS();
			sift_scope_bytes_read(&m->l0, m->slices_off + (uint64) pos * sizeof(batch[0]),
								  (uint64) take * sizeof(batch[0]), batch);
			if (m->l0_off64)
			{
				const uint64 hi_off = m->slices_off + (uint64) m->hdr.nl0_slices * sizeof(batch[0]);

				sift_scope_bytes_read(&m->l0, hi_off + (uint64) pos * sizeof(hi[0]),
									  (uint64) take * sizeof(hi[0]), hi);
			}
			for (uint32 j = 0; j < take; j++)
			{
				const uint64 off = m->l0_off64 ? (((uint64) hi[j] << 32) | batch[j].cube_off) : (uint64) batch[j].cube_off;

				if (batch[j].cube_len == 0)
					continue;
				if (off != start + bytes)
				{
					if (bytes > 0)
					{
						SIFT_INVARIANT(start + bytes <= m->slices_off,
									   "scope merge: level-0 pool extends into its directory");
						sift_scope_stream_range(out, &m->l0, start, bytes);
					}
					start = off;
					bytes = 0;
				}
				bytes += batch[j].cube_len;
			}
			pos += take;
		}
		if (bytes > 0)
		{
			SIFT_INVARIANT(start + bytes <= m->slices_off,
						   "scope merge: level-0 pool extends into its directory");
			sift_scope_stream_range(out, &m->l0, start, bytes);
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

/* Sequential read windows for stream-backed metadata sections (l2 roots, l1 nodes/hi, topk, monthmap) so 2-slot LZ4 readers do not thrash per key */
#define MERGE_SEC_WIN_BYTES	(16 * 1024)
#define MERGE_SEC_WIN_SLACK	(2 * 1024)

typedef struct MergeSecWin
{
	SiftScopeSection orig;
	MemoryContext mcxt;
	uint64		min_off;
	uint64		max_end;
	uint64		win_off;
	uint32		win_len;
	char	   *buf;
} MergeSecWin;

typedef struct MergeSrcWin
{
	MergeSecWin l2;
	MergeSecWin l1_nodes;
	MergeSecWin l1_hi;
	MergeSecWin topk;
	MergeSecWin monthmap;
	MergeSecWin excl_keys;
	SiftScopeExclFooter excl_ft;
	uint64		excl_ft_abs;
	bool		has_excl_ft;
	uint64		nodes_abs;
	uint64		hi_abs;
	bool		has_l1_hi;
} MergeSrcWin;

static void
sec_win_init(MergeSecWin *w, const SiftScopeSection *s, uint64 rel_min, uint64 rel_end, MemoryContext mcxt)
{
	*w = (MergeSecWin) {
		.orig = *s,
		.mcxt = mcxt,
		.min_off = s->off + rel_min,
		.max_end = s->off + Min(rel_end, s->len),
	};
}

static void
sec_win_read(void *arg, uint64 abs_off, uint64 len, void *dst)
{
	MergeSecWin *w = arg;
	uint64		new_off = abs_off;

	sift_phase_visit(sift_resource_id(scope_merge_keys, sec_win_read_visits, count));
	if (len == 0)
		return;
	if (abs_off < w->min_off || abs_off >= w->max_end || len > w->max_end - abs_off || len > MERGE_SEC_WIN_BYTES)
	{
		w->orig.read(w->orig.arg, abs_off, len, dst);
		return;
	}
	if (w->buf != NULL && abs_off >= w->win_off && abs_off - w->win_off <= w->win_len &&
		len <= w->win_len - (abs_off - w->win_off))
	{
		memcpy(dst, w->buf + (abs_off - w->win_off), (Size) len);
		return;
	}
	if (w->buf == NULL)
		w->buf = MemoryContextAlloc(w->mcxt, MERGE_SEC_WIN_BYTES);
	if (w->win_len > 0 && abs_off >= w->win_off && abs_off - w->win_off < w->win_len)
	{
		const uint64 slack = Min(abs_off - w->min_off, Min((uint64) MERGE_SEC_WIN_SLACK, (uint64) (MERGE_SEC_WIN_BYTES - len)));

		new_off = abs_off - slack;
	}
	w->win_off = new_off;
	w->win_len = (uint32) Min((uint64) MERGE_SEC_WIN_BYTES, w->max_end - new_off);
	w->orig.read(w->orig.arg, w->win_off, w->win_len, w->buf);
	memcpy(dst, w->buf + (abs_off - w->win_off), (Size) len);
}

static void
win_l1_read(void *arg, uint64 off, uint64 len, void *dst)
{
	MergeSrcWin *sw = arg;

	sift_phase_visit(sift_resource_id(scope_merge_keys, win_l1_read_visits, count));
	if (off < sw->nodes_abs)
		sw->l1_nodes.orig.read(sw->l1_nodes.orig.arg, off, len, dst);
	else if (!sw->has_l1_hi || off < sw->hi_abs)
		sec_win_read(&sw->l1_nodes, off, len, dst);
	else
		sec_win_read(&sw->l1_hi, off, len, dst);
}

static void
win_excl_read(void *arg, uint64 off, uint64 len, void *dst)
{
	MergeSrcWin *sw = arg;

	sift_phase_visit(sift_resource_id(scope_merge_keys, win_excl_read_visits, count));
	if (!sw->has_excl_ft && off == sw->excl_ft_abs && len == sizeof(sw->excl_ft))
	{
		sw->excl_keys.orig.read(sw->excl_keys.orig.arg, off, len, &sw->excl_ft);
		if (sw->excl_ft.keys_off <= sw->excl_keys.orig.len &&
			(uint64) sw->excl_ft.nkeys * sizeof(SiftScopeExclKey) <= sw->excl_keys.orig.len - sw->excl_ft.keys_off)
		{
			sw->excl_keys.min_off = sw->excl_keys.orig.off + sw->excl_ft.keys_off;
			sw->excl_keys.max_end = sw->excl_keys.min_off + (uint64) sw->excl_ft.nkeys * sizeof(SiftScopeExclKey);
		}
		sw->has_excl_ft = true;
		memcpy(dst, &sw->excl_ft, sizeof(sw->excl_ft));
		return;
	}
	if (sw->has_excl_ft && off == sw->excl_ft_abs && len == sizeof(sw->excl_ft))
	{
		memcpy(dst, &sw->excl_ft, sizeof(sw->excl_ft));
		return;
	}
	sec_win_read(&sw->excl_keys, off, len, dst);
}

static void
merge_win_setup(SiftScopeMeta *m, MergeSrcWin *sw, MemoryContext mcxt)
{
	memset(sw, 0, sizeof(*sw));
	if (m->l2.p == NULL && m->l2.read != NULL && m->hdr.nkeys > 0)
	{
		const uint64 end = m->roots_off + (uint64) m->hdr.nkeys * sizeof(SiftScopeL2Root);

		sec_win_init(&sw->l2, &m->l2, m->roots_off, end, mcxt);
		m->l2.read = sec_win_read;
		m->l2.arg = &sw->l2;
	}
	if (m->l1.p == NULL && m->l1.read != NULL && m->hdr.nl1_nodes > 0)
	{
		const uint64 hi_off = m->nodes_off + (uint64) m->hdr.nl1_nodes * sizeof(SiftScopeL1Node);
		const uint64 hi_end = m->l1_off64 ? hi_off + (uint64) m->hdr.nl1_nodes * sizeof(uint32) : hi_off;

		sw->nodes_abs = m->l1.off + m->nodes_off;
		sw->hi_abs = m->l1.off + hi_off;
		sw->has_l1_hi = m->l1_off64;
		sec_win_init(&sw->l1_nodes, &m->l1, m->nodes_off, hi_off, mcxt);
		if (m->l1_off64)
			sec_win_init(&sw->l1_hi, &m->l1, hi_off, hi_end, mcxt);
		m->l1.read = win_l1_read;
		m->l1.arg = sw;
	}
	if (m->topk.p == NULL && m->topk.read != NULL && m->topk.read != sift_scope_topk_read_blocks && m->topk.len > 0)
	{
		sec_win_init(&sw->topk, &m->topk, 0, m->topk.len, mcxt);
		m->topk.read = sec_win_read;
		m->topk.arg = &sw->topk;
	}
	if (m->monthmap.p == NULL && m->monthmap.read != NULL && m->monthmap.len > 0)
	{
		sec_win_init(&sw->monthmap, &m->monthmap, 0, m->monthmap.len, mcxt);
		m->monthmap.read = sec_win_read;
		m->monthmap.arg = &sw->monthmap;
	}
	if (m->excl.p == NULL && m->excl.read != NULL && m->excl.len >= sizeof(SiftScopeExclFooter))
	{
		sec_win_init(&sw->excl_keys, &m->excl, m->excl.len, m->excl.len, mcxt);
		sw->excl_ft_abs = m->excl.off + m->excl.len - sizeof(SiftScopeExclFooter);
		m->excl.read = win_excl_read;
		m->excl.arg = sw;
	}
}

static void
merge_win_free(MergeSrcWin *sw)
{
	if (sw->l2.buf != NULL)
		pfree(sw->l2.buf);
	if (sw->l1_nodes.buf != NULL)
		pfree(sw->l1_nodes.buf);
	if (sw->l1_hi.buf != NULL)
		pfree(sw->l1_hi.buf);
	if (sw->topk.buf != NULL)
		pfree(sw->topk.buf);
	if (sw->monthmap.buf != NULL)
		pfree(sw->monthmap.buf);
	if (sw->excl_keys.buf != NULL)
		pfree(sw->excl_keys.buf);
}

/* Streams keys [key_lo, key_hi) of the pair map that any source holds, one key and one L1 node at a time in a reset key_cx */
void
sift_scope_merge_key_range(const SiftScopeMergeJob *job, const uint32 *slice_base,
						   const uint32 *depth, uint32 nrings, bool wide,
						   uint32 key_lo, uint32 key_hi, SiftEmitStream *st, MemoryContext root_cx)
{
	MemoryContext win_cx = CurrentMemoryContext;
	SiftScopeMeta *src_meta = palloc(sizeof(SiftScopeMeta) * Max(job->nsrc, 1));
	MergeSrcWin *src_win = palloc(sizeof(MergeSrcWin) * Max(job->nsrc, 1));
	SiftJoinSrc *js = palloc0(sizeof(SiftJoinSrc) * job->nsrc);
	SiftScopeL2Root *rbuf = palloc(sizeof(SiftScopeL2Root) * job->nsrc);
	uint32	   *cursor = palloc0(sizeof(uint32) * job->nsrc);
	MemoryContext key_cx = sift_mem_allocset_exact_create(CurrentMemoryContext, "scope merge key");

	sift_phase_visit(sift_resource_id(scope_merge_keys, merge_key_range_visits, count));

	for (uint32 s = 0; s < job->nsrc; s++)
	{
		src_meta[s] = *job->src[s].meta;
		merge_win_setup(&src_meta[s], &src_win[s], win_cx);
	}

	if (key_lo < key_hi && key_lo > 0)
	{
		const int64 start_key = sift_spm_key_of(job->pm, key_lo);

		for (uint32 s = 0; s < job->nsrc; s++)
			cursor[s] = find_first_root_ge(&src_meta[s], start_key);
	}
	for (uint32 o = key_lo; o < key_hi; o++)
	{
		const int64 key = sift_spm_key_of(job->pm, o);
		uint32		nhave = 0,
					only = 0;

		CHECK_FOR_INTERRUPTS();
		for (uint32 s = 0; s < job->nsrc; s++)
		{
			const SiftScopeMeta *m = &src_meta[s];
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
				!sift_join_key_has_coalescible(js[only].meta, js[only].root))
			{
				sift_join_rec_copy_stream(st, js[only].meta, cursor[only], js[only].root,
										  js[only].slice_base != 0 ? sliced_ref : NULL,
										  (void *) &js[only].slice_base);
			}
			else
				(void) sift_join_key_stream(st, job->spec, key, js, job->nsrc, depth,
											nrings, wide, true, NULL, NULL);
			if ((o & 63) == 0 || o + 1 == key_hi)
				merge_sample_peak(job, root_cx);
			MemoryContextSwitchTo(old);
			MemoryContextReset(key_cx);
		}
		for (uint32 s = 0; s < job->nsrc; s++)
			cursor[s] += js[s].root != NULL;
		if (job->range_done == NULL && ((o & 63) == 63 || o + 1 == key_hi))
			sift_progress_build_count(o + 1, key_hi);
	}
	if (key_lo == 0 && key_hi == job->pm->nkeys)
	{
		for (uint32 s = 0; s < job->nsrc; s++)
			SIFT_INVARIANT(cursor[s] == src_meta[s].hdr.nkeys,
						   "scope merge: source %u has a key the pair map does not order (%u of %u)",
						   s, cursor[s], src_meta[s].hdr.nkeys);
	}
	else if (key_lo < key_hi)
	{
		const int64 end_key = sift_spm_key_of(job->pm, key_hi - 1);

		for (uint32 s = 0; s < job->nsrc; s++)
		{
			const SiftScopeMeta *m = &src_meta[s];

			if (key_hi == job->pm->nkeys)
				SIFT_INVARIANT(cursor[s] == m->hdr.nkeys,
							   "scope merge: source %u has a key past pair map (%u of %u)",
							   s, cursor[s], m->hdr.nkeys);
			else if (cursor[s] < m->hdr.nkeys)
				SIFT_INVARIANT(sift_scope_root_at(m, cursor[s], &rbuf[s])->scope_key > end_key,
							   "scope merge: source %u has a key the pair map does not order", s);
		}
	}
	for (uint32 s = 0; s < job->nsrc; s++)
		merge_win_free(&src_win[s]);
	sift_mem_delete_release(key_cx);
	pfree(src_meta);
	pfree(src_win);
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
merge_with_pools(const SiftScopeMergeJob *job, StringInfo out, SiftScopeMergeKeysFn keys_fn, SiftScopeMergeMonthsFn months_fn, void *arg, MergeL0 *l0, SiftScopePool *em_pool,
				 SiftEmitStream *volatile *stp)
{
	const SiftScopeMeta *m0 = job->src[0].meta;
	const uint32 total = sift_scope_merge_granules(job);
	const Size	part_budget = job->spec->mem_budget > 0 ? job->spec->mem_budget :
		sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, 1, 1);
	uint64		pool_limit = job->spec->pool_limit != 0 ? job->spec->pool_limit :
		sift_scope_inline_pool_cap((uint64) sift_mem_pool_cap(part_budget, 8));
	uint32	   *slice_base = palloc(sizeof(uint32) * job->nsrc);
	SiftScopeSection *routes = palloc(sizeof(SiftScopeSection) * job->nsrc);
	SiftEmit	em;
	SiftEmitStream *st;
	SiftPartContribWriter pcw = {0};
	uint32		nroutes = 0;
	bool		all_em = true;
	bool		em_day_masks = true;

	MemoryContext root_cx = CurrentMemoryContext;
	SiftScopePoolBudget local_budget = {.limit = part_budget, .live_cx = root_cx};
	SiftScopePoolBudget *pb = job->spec->pool_budget != NULL ? job->spec->pool_budget : &local_budget;

	sift_phase_visit(sift_resource_id(scope_build_merge, merge_with_pools_visits, count));
	if (job->peak_bytes != NULL)
		*job->peak_bytes = 0;
	for (uint32 s = 0; s < job->nsrc; s++)
	{
		SIFT_INVARIANT(job->src[s].meta->ntopk_rings == m0->ntopk_rings && ((job->src[s].meta->hdr.flags ^ m0->hdr.flags) & ~LAYOUT_FLAGS) == 0,
					   "scope merge: source %u has another shape (flags %x, %x)", s, job->src[s].meta->hdr.flags, m0->hdr.flags);
		SIFT_INVARIANT(sift_scope_sections_equal(&job->src[s].meta->dict, &m0->dict), "scope merge: source %u has another dictionary", s);
		if (!(job->src[s].meta->hdr.flags & SIFT_SMETA_ENTITY_MONTH))
			all_em = false;
		if (!(job->src[s].meta->hdr.flags & SIFT_SMETA_EM_DAY_MASKS))
			em_day_masks = false;
		if (job->src[s].meta->ent_route.len > 0)
			routes[nroutes++] = job->src[s].meta->ent_route;
	}
	SiftScopeWrite flat = {.append = sift_scope_write_flat, .arg = out, .len = out == NULL ? 0 : out->len};
	SiftScopeWrite *dest = job->spec->output != NULL ? job->spec->output : &flat;

	SIFT_INVARIANT(dest->len == 0, "scope merge: the output is not empty");
	merge_slices(job, dest, slice_base, l0);

	memset(&em, 0, sizeof(em));
	em.hdr = m0->hdr;
	sift_emit_parts(&em, job->spec->source, job->parts, job->nparts);
	if (job->part_ids != NULL && (job->spec->source == NULL || job->spec->source->write_owners == NULL))
		em.part_owners = job->part_ids;
	em.hdr.total_granules = total;
	em.hdr.schema_hash = job->spec->schema_hash;
	em.hdr.meta_epoch = job->spec->meta_epoch;
	memcpy(em.hdr.stamps, job->spec->stamps, sizeof(em.hdr.stamps));
	em.map_meas = &m0->map_meas;
	em.base_bins = m0->has_base_bins ? &m0->base_bins : NULL;
	em.list_meas = &m0->list_meas;
	em.absorbed = job->spec->absorbed;
	em.dim_desc = m0->dim_desc;
	em.ndims_meta = m0->ndims_meta;
	em.rollup_def = m0->rollup_def;
	em.nrollups_meta = m0->nrollups_meta;
	em.pairs = job->pm;
	em.l0.len = dest->len;
	em.l0_entries = NULL;
	em.l0_entries_sec = (SiftScopeSection) {.len = (uint64) l0->n * sizeof(SiftScopeL0SliceEntry),
		.read = merge_entries, .arg = l0};
	em.l0_nentries = l0->n;
	em.dict = m0->dict;
	em.route_union = routes;
	em.route_nunion = nroutes;
	em.legacy_f2 = job->spec->legacy_f2;
	em.opt_stream_v2 = job->spec->opt_stream_v2;

	st = *stp = sift_emit_stream_begin(NULL, dest, &em, pool_limit, CurrentMemoryContext);
	sift_emit_stream_set_budget(st, pb);
	sift_emit_stream_share_room(st, part_budget);
	sift_emit_stream_set_peak(st, root_cx, job->peak_bytes);
	merge_sample_peak(job, root_cx);
	em.l0 = (SiftScopeSection) {0};
	em.l0_entries = NULL;
	em.l0_entries_sec = (SiftScopeSection) {0};

	keys_fn(job, slice_base, total > SIFT_TOPK_COMPACT_GRANS, st, root_cx, arg);

	if (all_em && months_fn != NULL)
	{
		SiftScopeWrite wr = {.append = sift_scpool_write_cb, .arg = em_pool};

		sift_scpool_init(em_pool, CurrentMemoryContext, pool_limit);
		sift_scpool_attach_budget(em_pool, pb);
		months_fn(&wr, arg);
		em.entity_month = sift_scpool_section(em_pool);
	}
	else if (all_em)
		em.entity_month = merge_entity_months(job, em_pool, pool_limit);
	if (!all_em || !entity_months_kept(&em.entity_month, job->spec->nrows))
	{
		em.entity_month = (SiftScopeSection) {0};
		em.hdr.flags &= ~(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
	}
	else if (em_day_masks && em.entity_month.len > 0)
		em.hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
	else
		em.hdr.flags &= ~SIFT_SMETA_EM_DAY_MASKS;
	SiftScopePool mp_pool = {0};

	if (em.part_owners != NULL || (job->spec->source != NULL && job->spec->source->write_owners != NULL))
		sift_pcontrib_merge_sources(job, &pcw, pool_limit, &em.part_contrib);
	sift_scpool_init(&mp_pool, CurrentMemoryContext, pool_limit);
	sift_scpool_attach_budget(&mp_pool, pb);
	if (!sift_mpost_merge_sources(job, &mp_pool, &em.member_postings))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: malformed member postings section"));
	{
		StringInfoData lc_buf = {0};
		const SiftScopeMeta **lc_src = job->nsrc > 0 ? palloc(job->nsrc * sizeof(*lc_src)) : NULL;

		for (uint32 i = 0; i < job->nsrc; i++)
			lc_src[i] = job->src[i].meta;
		initStringInfo(&lc_buf);
		if (lc_src != NULL && sift_slc_merge(lc_src, job->nsrc, &lc_buf))
		{
			em.list_cube = (SiftScopeSection) {.p = lc_buf.data, .len = (uint64) lc_buf.len};
			em.hdr.flags |= SIFT_SMETA_LIST_CUBE;
		}
		else
			em.hdr.flags &= ~SIFT_SMETA_LIST_CUBE;
		if (lc_src != NULL)
			pfree(lc_src);
		merge_sample_peak(job, root_cx);
		sift_emit_stream_finish(st, &em);
		if (lc_buf.data != NULL)
			pfree(lc_buf.data);
	}
	sift_scpool_close(&mp_pool);
	sift_pcw_close(&pcw);
	*stp = NULL;
	pfree(slice_base);
	pfree(routes);
}

void
sift_scope_merge_with(const SiftScopeMergeJob *job, StringInfo out, SiftScopeMergeKeysFn keys_fn, SiftScopeMergeMonthsFn months_fn, void *arg)
{
	MemoryContext cx = CurrentMemoryContext;
	MergeL0    *l0 = palloc0(sizeof(MergeL0));
	SiftScopePool *em_pool = palloc0(sizeof(SiftScopePool));
	SiftEmitStream *volatile st = NULL;

	PG_TRY();
	{
		merge_with_pools(job, out, keys_fn, months_fn, arg, l0, em_pool, &st);
		sift_scpool_close(em_pool);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_emit_stream_abort(st);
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
	sift_scope_merge_with(job, out, merge_keys_serial, NULL, NULL);
}
