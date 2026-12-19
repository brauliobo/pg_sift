/*
 * col/f2/cube/assemble_em.c - entity-month incremental refresh helpers split out of assemble.c.
 */
/* check-memory: allow-allocs the arrays follow the affected entities and granules of one summary refresh */
#include "core/host.h"

#include "core/cmp.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/part_contrib.h"

#define EM_AFFECTED_CAP			4096U
#define EM_UNMAPPED_SCAN_MAX	1024U

static inline bool
bit_test(const uint64 *bits, uint32 g)
{
	return (bits[g >> 6] & (UINT64CONST(1) << (g & 63))) != 0;
}

static inline void
bit_set(uint64 *bits, uint32 g)
{
	bits[g >> 6] |= UINT64CONST(1) << (g & 63);
}

static bool
i64_in_sorted(const int64 *v, uint32 n, int64 x)
{
	uint32		pos = sift_i64_lower_bound(v, n, x);

	return pos < n && v[pos] == x;
}

static void
i64_push(int64 **arr, uint32 *n, uint32 *cap, int64 v)
{
	if (*n == *cap)
	{
		*cap = *cap == 0 ? 64 : *cap * 2;
		*arr = *arr == NULL ? palloc(sizeof(int64) * (*cap)) : repalloc(*arr, sizeof(int64) * (*cap));
	}
	(*arr)[(*n)++] = v;
}

static uint32
i64_dedup(int64 *arr, uint32 n)
{
	uint32		u = 0;

	if (n <= 1)
		return n;
	qsort(arr, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || arr[u - 1] != arr[i])
			arr[u++] = arr[i];
	return u;
}

static void
em_collect_section_ents(const SiftScopeSection *sec, int64 **arr, uint32 *n, uint32 *cap)
{
	SiftScopeEntityMonthHeader hdr;
	SiftScopeEntityMonthEntry buf[64];
	int64		prev = 0;
	bool		have = false;

	if (sec->len < sizeof(hdr))
		return;
	sift_scope_bytes_read(sec, sec->len - sizeof(hdr), sizeof(hdr), &hdr);
	if (hdr.magic != SIFT_ENT_MONTH_MAGIC || hdr.nentries == 0)
		return;
	for (uint32 pos = 0; pos < hdr.nentries;)
	{
		uint32		take = Min((uint32) 64, hdr.nentries - pos);

		sift_scope_bytes_read(sec, hdr.entries_off + (uint64) pos * sizeof(buf[0]),
							  (uint64) take * sizeof(buf[0]), buf);
		for (uint32 i = 0; i < take; i++)
		{
			if (!have || buf[i].entity_id != prev)
			{
				i64_push(arr, n, cap, buf[i].entity_id);
				prev = buf[i].entity_id;
				have = true;
			}
		}
		pos += take;
	}
}

/* The members whose pairs the refresh changes, ascending: the pairs of the job are not theirs in the old object */
void
sift_refresh_job_changed(SiftRefreshJob *job, const SiftScopeDirty *dirty, uint32 ndirty)
{
	int64	   *v = NULL;
	uint32		n = 0,
				cap = 0;

	for (uint32 d = 0; d < ndirty; d++)
		for (uint32 i = 0; i < dirty[d].nmembers; i++)
			i64_push(&v, &n, &cap, dirty[d].members[i]);
	job->changed = v;
	job->nchanged = i64_dedup(v, n);
}

static void
i64_push_all(int64 **arr, uint32 *n, uint32 *cap, const int64 *v, uint32 nv, bool skip_unassigned)
{
	for (uint32 j = 0; j < nv; j++)
		if (!skip_unassigned || v[j] != SIFT_SCOPE_UNASSIGNED_KEY)
			i64_push(arr, n, cap, v[j]);
}

/* Appends the keys whose nodes in the old object hold the rows of e: its old pairs or route, or the pairs of the job when the old object records
 * neither and the refresh does not change the pairs of e; returns how many */
static uint32
em_old_keys(const SiftRefreshJob *job, int64 e, int64 **keys, uint32 *nkeys, uint32 *cap)
{
	const SiftScopeMeta *old = job->old;
	const uint32 before = *nkeys;
	int64		kbuf[32];

	if (old->pair_ckpt_v2.len > 0 || old->member_keys.len > 0)
	{
		uint32		nk = sift_scope_member_keys(old, e, kbuf, lengthof(kbuf));
		int64	   *big = nk > lengthof(kbuf) ? palloc(sizeof(int64) * nk) : kbuf;

		if (big != kbuf)
			(void) sift_scope_member_keys(old, e, big, nk);
		i64_push_all(keys, nkeys, cap, big, nk, false);
		if (big != kbuf)
			pfree(big);
	}
	if (old->ent_route.len > 0)
	{
		uint32		nh = 0;

		if (sift_scope_ent_route(old, e, kbuf, lengthof(kbuf), &nh) != SIFT_ROUTE_NONE && nh > 0)
		{
			int64	   *big = nh > lengthof(kbuf) ? palloc(sizeof(int64) * nh) : kbuf;

			if (big != kbuf)
				(void) sift_scope_ent_route(old, e, big, nh, &nh);
			i64_push_all(keys, nkeys, cap, big, nh, true);
			if (big != kbuf)
				pfree(big);
		}
	}
	if (old->pair_ckpt_v2.len == 0 && old->member_keys.len == 0 && old->ent_route.len == 0 && job->pairs != NULL && !i64_in_sorted(job->changed, job->nchanged, e))
	{
		SiftScopeOwners it = sift_spm_owners(job->pairs, e);
		uint32		ord;

		while (sift_spm_next(&it, &ord))
			i64_push(keys, nkeys, cap, sift_spm_key_of(job->pairs, ord));
	}
	return *nkeys - before;
}

/* Every entity of the old entity months that no key of the old object holds, and every member whose pairs change: a retired part may have held
 * rows of them that no level-1 node names */
static void
em_collect_unmapped_ents(const SiftRefreshJob *job, int64 **ents, uint32 *n, uint32 *cap)
{
	int64	   *old_ents = NULL,
			   *keys = NULL;
	uint32		nold = 0,
				cap_old = 0,
				nkeys = 0,
				cap_keys = 0;

	i64_push_all(ents, n, cap, job->changed, job->nchanged, false);
	em_collect_section_ents(&job->old->entity_month, &old_ents, &nold, &cap_old);
	for (uint32 i = 0; i < nold; i++)
	{
		nkeys = 0;
		if (em_old_keys(job, old_ents[i], &keys, &nkeys, &cap_keys) == 0)
			i64_push(ents, n, cap, old_ents[i]);
	}
	if (old_ents != NULL)
		pfree(old_ents);
	if (keys != NULL)
		pfree(keys);
}

/* Collects sorted unique entity_ids that may have rows in retired parts or have rows in newly added compacted parts */
static bool
em_collect_affected_ents(const SiftRefreshJob *job, const SiftScopeMeta *fresh, uint64 added_grans, int64 **out, uint32 *nout)
{
	const SiftScopeMeta *old = job->old;
	int64	   *ents = NULL;
	uint32		n = 0,
				cap = 0;

	if (added_grans > 0 && fresh->entity_month.len > 0)
		em_collect_section_ents(&fresh->entity_month, &ents, &n, &cap);
	em_collect_unmapped_ents(job, &ents, &n, &cap);
	for (uint32 p = 0; p < job->nplans; p++)
	{
		const SiftKeyPlan *pl = &job->plans[p];

		if (pl->old == NULL || pl->dirty_node == NULL)
			continue;
		for (uint32 i = 0; i < pl->old->l1_count; i++)
		{
			const SiftScopeL1Node *nd;

			if (!pl->dirty_node[i])
				continue;
			nd = sift_scope_node_at(old, pl->old->l1_first + i, &(SiftScopeL1Node) {0});
			if (!(nd->flags & SIFT_L1_HAS_BLOOM) && nd->bloom_len > 0)
			{
				const uint64 boff = (nd->flags & SIFT_L1_REL_OFF) != 0 ? sift_scope_l1_base(old, nd) + nd->bloom_off : (uint64) nd->bloom_off;
				const uint32 nm = nd->bloom_len / sizeof(int64);
				int64	   *buf = palloc(sizeof(int64) * Max(nm, 1));

				sift_scope_bytes_read(&old->l1, boff, (uint64) nm * sizeof(int64), buf);
				i64_push_all(&ents, &n, &cap, buf, nm, false);
				pfree(buf);
			}
			else if (nd->member_count > 0)
			{
				if (job->sub == NULL)
				{
					if (ents != NULL)
						pfree(ents);
					*out = NULL;
					*nout = 0;
					return false;
				}
				sift_pck2_collect_node_ents(old, nd, job->sub, &ents, &n, &cap);
			}
		}
	}
	*nout = i64_dedup(ents, n);
	*out = ents;
	return true;
}

/* Marks only still-live old granules (< job->all_lo) that may contain an entity in affected[0..naffected) */
static bool
em_mark_affected_granules(const SiftRefreshJob *job, const SiftScopeGranSource *src,
						  const int64 *affected, uint32 naffected, uint64 live_old_grans, uint64 *scan_bits)
{
	const SiftScopeMeta *old = job->old;
	const uint64 nwords = ((uint64) job->all_lo + 63) / 64;
	uint64	   *live_bits = palloc0(sizeof(uint64) * Max(nwords, (uint64) 1));
	int64	   *keys = NULL,
			   *unmapped = NULL;
	uint32		nkeys = 0,
				cap_keys = 0,
				nunmapped = 0,
				cap_unmapped = 0;

	for (uint32 p = 0; p < job->nparts; p++)
	{
		const SiftScopePartMapEntry *pe = &job->parts[p];

		if (pe->part_gen == 0 || pe->base_granule_idx >= job->all_lo)
			continue;
		for (uint32 g = pe->base_granule_idx; g < pe->base_granule_idx + pe->ngranules && g < job->all_lo; g++)
			bit_set(live_bits, g);
	}
	for (uint32 i = 0; i < naffected; i++)
		if (em_old_keys(job, affected[i], &keys, &nkeys, &cap_keys) == 0)
			i64_push(&unmapped, &nunmapped, &cap_unmapped, affected[i]);
	nkeys = i64_dedup(keys, nkeys);
	for (uint32 k = 0; k < nkeys; k++)
	{
		SiftScopeL2Root rbuf;
		const SiftScopeL2Root *r = sift_scope_l2_find(old, keys[k], &rbuf);

		if (r == NULL)
			continue;
		for (uint32 i = 0; i < r->l1_count; i++)
		{
			const SiftScopeL1Node *nd = sift_scope_node_at(old, r->l1_first + i, &(SiftScopeL1Node) {0});
			SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

			if (!sift_scope_node_hits_any(old, nd, affected, naffected))
				continue;
			SIFT_INVARIANT(nd->nrefs <= SIFT_SCOPE_L1_CAP, "scope refresh em: node of %u refs", nd->nrefs);
			sift_scope_node_refs(old, nd, refs);
			for (uint32 q = 0; q < nd->nrefs; q++)
			{
				uint32		g = refs[q].global_granule_idx;

				if (g < job->all_lo && bit_test(live_bits, g))
				{
					if (job->part_ids != NULL && job->ndirty_part_ids > 0)
					{
						uint64		pid = sift_scope_part_id_in(job->parts, job->base_order, job->part_ids, job->nparts, g);

						if (pid != 0 && !sift_u64_in_sorted(job->dirty_part_ids, job->ndirty_part_ids, pid))
						{
							if (keys != NULL) pfree(keys);
							if (unmapped != NULL) pfree(unmapped);
							pfree(live_bits);
							return false;
						}
					}
					bit_set(scan_bits, g);
				}
			}
		}
	}
	if (keys != NULL)
		pfree(keys);
	if (nunmapped > 0)
	{
		if (live_old_grans > EM_UNMAPPED_SCAN_MAX)
		{
			pfree(unmapped);
			pfree(live_bits);
			return false;
		}
		for (uint32 g = 0; g < job->all_lo; g++)
		{
			SiftScopeGranHead h = {0};

			if (!bit_test(live_bits, g) || bit_test(scan_bits, g))
				continue;
			src->head(src->arg, g, &h);
			if (h.nrows > 0 && (!h.member.has_min_max || sift_set_meets_i64(unmapped, nunmapped, h.member.min, h.member.max)))
				bit_set(scan_bits, g);
		}
		pfree(unmapped);
	}
	pfree(live_bits);
	return true;
}

/* A granule of one member folded whole: without the rows its cube must tell the months of all of them, else false */
static bool
em_fold_whole(SiftEntityMonthAcc *acc, const SiftScopeGranSource *src, uint32 g, const SiftScopeGranHead *h, bool has_time, uint8 is_excl)
{
	SiftScopeGranCube gc = {0};

	if (src->rows != NULL)
	{
		(void) sift_em_fold_granule(acc, src, g, h, NULL, has_time, is_excl);
		return true;
	}
	if (has_time && h->time.nnull > 0 && h->time.nnull < h->nrows)
		return false;
	src->cube(src->arg, g, &gc);
	if (has_time && h->time.nnull == 0 && (gc.months == NULL || gc.months->n == 0))
		return false;
	(void) sift_em_fold_granule(acc, src, g, h, &gc, has_time, is_excl);
	return true;
}

static bool
rebuild_affected_em(const SiftRefreshJob *job, const SiftScopeGranSource *src,
					const int64 *affected, uint32 naffected, const uint64 *scan_bits,
					uint64 pool_inline, SiftScopePool *out_pool)
{
	const SiftScopeBuildSpec *spec = &job->spec;
	const bool	has_time = spec->time_leaf >= 0;
	const bool	dual = (spec->flags & SIFT_SMETA_DUAL_EXCL) != 0;
	const bool	filt = (spec->flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
	MemoryContext em_cx = sift_mem_allocset_create(CurrentMemoryContext, "scope refresh em");
	MemoryContext gcx = sift_mem_allocset_create(em_cx, "scope refresh em gran");
	Size		budget = spec->mem_budget > 0 ? (Size) spec->mem_budget / 4 : (Size) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1);
	SiftEntityMonthAcc *acc = sift_em_begin(em_cx, spec->shape, spec->bin_cut, Max(budget, (Size) (64 * 1024)), 0);
	SiftScopeWrite wr = {.append = sift_scpool_write_cb, .arg = out_pool, .read = sift_scpool_read};
	const uint64 nwords = ((uint64) job->all_lo + 63) / 64;
	bool		ok;

	for (uint64 w = 0; w < nwords; w++)
	{
		uint64		bits = scan_bits[w];

		while (bits != 0)
		{
			uint32		g = (uint32) (w * 64 + (uint64) __builtin_ctzll(bits));
			SiftScopeGranHead h = {0};
			MemoryContext prev_cx = MemoryContextSwitchTo(gcx);

			bits &= bits - 1;
			CHECK_FOR_INTERRUPTS();
			if (job->part_ids != NULL)
				sift_em_set_part(acc, sift_scope_part_id_in(job->parts, job->base_order, job->part_ids, job->nparts, g));
			src->head(src->arg, g, &h);
			if (h.nrows > 0)
			{
				const bool	single_mem = h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max;
				const bool	all_live = !filt || (h.has_filter_zone && h.filter.nnull == h.nrows);
				const bool	all_excl = filt && h.has_filter_zone && h.filter.nnull == 0;
				bool		handled = false;

				if (single_mem && affected != NULL && !i64_in_sorted(affected, naffected, h.member.min))
					handled = true;
				else if (single_mem && !spec->row_filter && src->cube != NULL && (all_live || (dual && all_excl)))
				{
					handled = em_fold_whole(acc, src, g, &h, has_time, all_excl ? 1 : 0);
#ifdef SIFT_TESTING
					if (handled)
						((SiftRefreshJob *) job)->em_repair_rows += h.nrows;
#endif
				}
				if (!handled && (!all_excl || dual) && src->rows == NULL)
				{
					MemoryContextSwitchTo(prev_cx);
					sift_em_drop(acc);
					MemoryContextDelete(em_cx);
					return false;
				}
				if (!handled && (!all_excl || dual))
				{
					SiftScopeRows rows = {.want_filter = filt || spec->row_filter};
					const SiftScopeDictMap *map = NULL;

					src->rows(src->arg, g, &rows, &map);
#ifdef SIFT_TESTING
					((SiftRefreshJob *) job)->em_repair_rows += rows.n;
#endif
					for (uint32 r = 0; r < rows.n; r++)
					{
						bool		excl = rows.excluded != NULL && rows.excluded[r];

						if (rows.member_null != NULL && rows.member_null[r])
							continue;
						if (excl && !dual)
							continue;
						if (affected != NULL && !i64_in_sorted(affected, naffected, rows.member[r]))
							continue;
						sift_em_add_row_map(acc, rows.member[r], &rows, r, map, excl ? 1 : 0);
					}
				}
			}
			MemoryContextSwitchTo(prev_cx);
			MemoryContextReset(gcx);
		}
	}
	sift_scpool_init(out_pool, CurrentMemoryContext, pool_inline);
	ok = sift_em_finish(acc, &wr);
	if (!ok)
		sift_scpool_close(out_pool);
	MemoryContextDelete(em_cx);
	return ok;
}

bool
sift_refresh_part_local_em(const SiftRefreshJob *job, const SiftScopeMeta *fresh, const SiftScopeGranSource *src,
						   uint64 added_grans, uint64 pool_inline, SiftScopePool *out_pool, bool repair_all)
{
	const uint64 nwords = ((uint64) job->all_lo + 63) / 64;
	uint64	   *scan_bits = palloc0(sizeof(uint64) * Max(nwords, (uint64) 1));
	bool		any_live_dirty = false, have_rebuilt = false;
	SiftScopePool rebuilt_pool = {0};
	SiftScopeSection extras[2];
	uint32		nextras = 0;
	SiftScopeWrite em_wr;

	for (uint32 p = 0; p < job->nparts; p++)
	{
		const SiftScopePartMapEntry *pe = &job->parts[p];

		if (pe->part_gen == 0 || pe->base_granule_idx >= job->all_lo ||
			(!repair_all && (job->part_ids[p] == 0 ||
							 !sift_u64_in_sorted(job->dirty_part_ids, job->ndirty_part_ids, job->part_ids[p]))))
			continue;
		for (uint32 g = pe->base_granule_idx; g < pe->base_granule_idx + pe->ngranules && g < job->all_lo; g++, any_live_dirty = true)
			bit_set(scan_bits, g);
	}
	if (any_live_dirty)
	{
		have_rebuilt = rebuild_affected_em(job, src, NULL, 0, scan_bits, pool_inline, &rebuilt_pool);
		if (!have_rebuilt) { pfree(scan_bits); return false; }
		if (rebuilt_pool.len > 0 && nextras < 2)
			extras[nextras++] = sift_scpool_section(&rebuilt_pool);
	}
	pfree(scan_bits);
	if (added_grans > 0 && fresh->entity_month.len > 0 && nextras < 2)
		extras[nextras++] = fresh->entity_month;
	sift_scpool_init(out_pool, CurrentMemoryContext, pool_inline);
	out_pool->borrow_source = job->spec.output != NULL ? job->spec.output->borrow_source : NULL;
	em_wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = out_pool, .read = sift_scpool_read, .borrow = sift_scpool_borrow};
	if (repair_all)
		sift_em_merge_sections(extras, nextras, &em_wr);
	else
		sift_em_merge_filtered_parts(&job->old->entity_month, NULL, 0, job->dirty_part_ids, job->ndirty_part_ids, extras, nextras, &em_wr);
	if (have_rebuilt)
		sift_scpool_close(&rebuilt_pool);
	return true;
}

bool
sift_refresh_partial_em(const SiftRefreshJob *job, const SiftScopeMeta *fresh, const SiftScopeGranSource *src,
						uint64 live_old_grans, uint64 added_grans, uint64 pool_inline, SiftScopePool *out_pool)
{
	const SiftScopeMeta *old = job->old;
	int64	   *affected = NULL;
	uint32		naffected = 0;
	uint32		old_entries = sift_em_nentries(&old->entity_month);
	SiftScopePool rebuilt_pool = {0};
	bool		have_rebuilt = false;
	SiftScopeSection extras[2];
	uint32		nextras = 0;
	SiftScopeWrite em_wr;

	if (job->part_ids != NULL && job->ndirty_part_ids > 0 && sift_em_has_parts(&old->entity_month))
		return sift_refresh_part_local_em(job, fresh, src, added_grans, pool_inline, out_pool, false);

	if (!em_collect_affected_ents(job, fresh, added_grans, &affected, &naffected))
		return false;

	if (naffected > EM_AFFECTED_CAP ||
		(live_old_grans > 256 && old_entries > 0 && (uint64) naffected * 4 > old_entries))
	{
		if (affected != NULL)
			pfree(affected);
		return false;
	}
	if (naffected > 0)
	{
		const uint64 nwords = ((uint64) job->all_lo + 63) / 64;
		uint64	   *scan_bits = palloc0(sizeof(uint64) * Max(nwords, (uint64) 1));
		bool		ok;

		ok = em_mark_affected_granules(job, src, affected, naffected, live_old_grans, scan_bits);
		if (ok)
			have_rebuilt = rebuild_affected_em(job, src, affected, naffected, scan_bits, pool_inline, &rebuilt_pool);
		pfree(scan_bits);
		if (!ok || !have_rebuilt)
		{
			if (have_rebuilt)
				sift_scpool_close(&rebuilt_pool);
			pfree(affected);
			return false;
		}
		if (rebuilt_pool.len > 0 && nextras < 2)
			extras[nextras++] = sift_scpool_section(&rebuilt_pool);
	}
	if (added_grans > 0 && fresh->entity_month.len > 0 && nextras < 2)
		extras[nextras++] = fresh->entity_month;
	sift_scpool_init(out_pool, CurrentMemoryContext, pool_inline);
	out_pool->borrow_source = job->spec.output != NULL ? job->spec.output->borrow_source : NULL;
	em_wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = out_pool, .read = sift_scpool_read, .borrow = sift_scpool_borrow};
	sift_em_merge_filtered(&old->entity_month, affected, naffected, extras, nextras, &em_wr);
	if (have_rebuilt)
		sift_scpool_close(&rebuilt_pool);
	if (affected != NULL)
		pfree(affected);
	return true;
}
