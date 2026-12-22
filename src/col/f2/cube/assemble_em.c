/*
 * col/f2/cube/assemble_em.c - entity-month incremental refresh helpers split out of assemble.c.
 */
/* check-memory: allow-allocs the arrays follow the affected entities and granules of one summary refresh */
#include "core/host.h"

#include "core/cmp.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/kept.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/emit_stream.h"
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
	SiftEntityMonthAcc *acc = sift_em_begin(em_cx, spec->shape, spec->bin_cut, budget, 0);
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

static bool
read_sec_footer(const SiftScopeSection *sec, uint32 rec_size, uint32 *nrec_out, uint64 *recs_off_out, uint64 *pool_out, bool *off64_out)
{
	uint32		f[2];
	uint64		pool,
				extra,
				rbytes;

	if (sec->len < 16)
		return false;
	sift_scope_bytes_read(sec, sec->len - 16, sizeof(f), f);
	sift_scope_bytes_read(sec, sec->len - 8, sizeof(pool), &pool);
	extra = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0 ? (uint64) f[0] * sizeof(uint32) : 0;
	rbytes = (uint64) f[0] * rec_size;
	if (rbytes > sec->len - 16 || extra > sec->len - 16 - rbytes || pool > sec->len - 16 - extra - rbytes)
		return false;
	*nrec_out = f[0];
	*recs_off_out = sec->len - 16 - extra - rbytes;
	*pool_out = pool;
	if (off64_out != NULL)
		*off64_out = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0;
	return true;
}

static uint32
sec_key_bound(const SiftScopeSection *sec, uint64 recs_off, uint32 lo, uint32 nrec, uint32 rec_size, uint32 key_ord, bool upper)
{
	uint32		hi = nrec;

	if (lo < nrec)
	{
		uint32		ko;

		sift_scope_bytes_read(sec, recs_off + (uint64) lo * rec_size, sizeof(ko), &ko);
		if (!upper && ko >= key_ord)
			return lo;
		if (upper && ko > key_ord)
			return lo;
		if (upper && ko == key_ord)
		{
			uint32		p = lo + 1;

			while (p < nrec && p - lo < 8)
			{
				sift_scope_bytes_read(sec, recs_off + (uint64) p * rec_size, sizeof(ko), &ko);
				if (ko > key_ord)
					return p;
				p++;
			}
			lo = p;
		}
	}
	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		uint32		ko;

		sift_scope_bytes_read(sec, recs_off + (uint64) mid * rec_size, sizeof(ko), &ko);
		if (ko < key_ord || (upper && ko == key_ord))
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

static void
patch_desc_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag,
				   const SiftScopeSection *old_sec, const SiftScopeSection *pat_sec,
				   const SiftRefreshJob *job, uint32 rec_size, bool is_year)
{
	uint32		old_nrec = 0, pat_nrec = 0, new_nrec = 0, cur = 0, pi = 0;
	uint64		old_roff = 0, old_pool = 0, pat_roff = 0, pat_pool = 0;
	uint64		s, delta, pool;
	uint32		f[2];

	if (!read_sec_footer(old_sec, rec_size, &old_nrec, &old_roff, &old_pool, NULL) ||
		!read_sec_footer(pat_sec, rec_size, &pat_nrec, &pat_roff, &pat_pool, NULL))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: malformed descriptor section footer"));
	s = sift_emit_begin_section(out, dir, nsec, tag);
	if (old_pool > 0)
		sift_scope_stream_range(out, old_sec, 0, old_pool);
	sift_scope_write_pad(out);
	delta = out->len - s;
	if (pat_pool > 0)
		sift_scope_stream_range(out, pat_sec, 0, pat_pool);
	sift_scope_write_pad(out);
	pool = out->len - s;
	for (uint32 ip = 0; ip < job->nplans; ip++)
	{
		const uint32 ord = job->plans[ip].old_ord;
		const uint32 lo = sec_key_bound(old_sec, old_roff, cur, old_nrec, rec_size, ord, false);
		const uint32 hi = sec_key_bound(old_sec, old_roff, lo, old_nrec, rec_size, ord, true);

		if (lo > cur)
		{
			sift_scope_stream_range(out, old_sec, old_roff + (uint64) cur * rec_size, (uint64) (lo - cur) * rec_size);
			new_nrec += lo - cur;
		}
		while (pi < pat_nrec)
		{
			uint32		ko;

			sift_scope_bytes_read(pat_sec, pat_roff + (uint64) pi * rec_size, sizeof(ko), &ko);
			if (ko < ip)
			{
				pi++;
				continue;
			}
			if (ko > ip)
				break;
			if (is_year)
			{
				SiftScopeYearCell c;

				sift_scope_bytes_read(pat_sec, pat_roff + (uint64) pi * sizeof(c), sizeof(c), &c);
				c.key_ord = ord;
				c.cube_off += delta;
				sift_scope_write(out, &c, sizeof(c));
			}
			else
			{
				SiftScopeDayBlockEntry e;

				sift_scope_bytes_read(pat_sec, pat_roff + (uint64) pi * sizeof(e), sizeof(e), &e);
				e.key_ord = ord;
				e.off += delta;
				sift_scope_write(out, &e, sizeof(e));
			}
			new_nrec++;
			pi++;
		}
		cur = hi;
	}
	if (cur < old_nrec)
	{
		sift_scope_stream_range(out, old_sec, old_roff + (uint64) cur * rec_size, (uint64) (old_nrec - cur) * rec_size);
		new_nrec += old_nrec - cur;
	}
	f[0] = new_nrec;
	f[1] = 0;
	sift_scope_write(out, f, sizeof(f));
	sift_scope_write(out, &pool, sizeof(pool));
	sift_emit_end_section(out, dir, nsec, s);
}

bool
sift_refresh_try_patch(SiftRefreshJob *job, const SiftScopeMeta *old, const SiftScopeMeta *fresh,
					   SiftEmit *em, bool renumber, bool track_pcontrib, bool wide, uint64 pool_inline)
{
	SiftScopePool pat_pool;
	SiftScopeWrite pat_wr;
	SiftEmit	pat_em;
	SiftEmitStream *pst;
	SiftScopeMeta patched;
	SiftScopeSection pat_sec;
	SiftOptWriters opt_wr = {0};
	bool		use_opt;
	uint32		fresh_ik = 0;
	MemoryContext key_cx;
	uint32		old_nnodes = 0, pat_nnodes = 0, old_nl2 = 0, pat_nl2 = 0;
	uint64		old_l1_roff = 0, old_l1_pool = 0, pat_l1_roff = 0, pat_l1_pool = 0;
	uint64		old_l2_roff = 0, old_l2_pool = 0, pat_l2_roff = 0, pat_l2_pool = 0;
	bool		old_l1_off64 = false, pat_l1_off64 = false;
	SiftScopeWrite *out = job->spec.output;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nsec = 0;
	bool		l0_off64 = false;
	uint64		s, l1_delta, topk_delta = 0, mm_delta, l2_delta, pool;
	uint16		topk_flags = 0;
	int64	   *keydir;
	uint32		nkeydir;
	SiftScopeMetaHeader hdr;
	SiftScopePool mp_pool = {0};

	if (out == NULL || out->borrow == NULL || out->borrow_source == NULL ||
		job->spec.legacy_f2 || renumber || job->nretired_gens != 0 || job->nchanged != 0 || track_pcontrib ||
		old->hdr.nkeys == 0 || job->nplans == 0 || job->nplans * 16 >= old->hdr.nkeys ||
		old->part_contrib.len != 0 || old->excl.len != 0 || fresh->excl.len != 0 ||
		old->entity_month.len != 0 || fresh->entity_month.len != 0 ||
		(old->hdr.flags & (SIFT_SMETA_L1_OFF64 | SIFT_SMETA_OFF64)) != 0)
		return false;
	for (uint32 ip = 0; ip < job->nplans; ip++)
		if (job->plans[ip].old == NULL || job->plans[ip].old_ord >= old->hdr.nkeys ||
			(ip > 0 && job->plans[ip].old_ord <= job->plans[ip - 1].old_ord))
			return false;

	use_opt = !em->legacy_f2 && !em->no_opt_streams &&
		(em->ndims_meta > 0 || em->nrollups_meta > 0 || (em->hdr.flags & SIFT_SMETA_DSETS) != 0);
	if (use_opt)
	{
		sift_opt_writers_init(&opt_wr, CurrentMemoryContext, pool_inline, NULL);
		if (old->dset_streams.len > 0 || old->lazy_groups.len > 0)
			sift_opt_writers_seed(&opt_wr, old);
	}
	sift_scpool_init(&pat_pool, CurrentMemoryContext, pool_inline);
	pat_wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &pat_pool, .read = sift_scpool_read};
	pat_em = *em;
	pat_em.l0 = (SiftScopeSection) {0};
	pat_em.l0_entries = NULL;
	pat_em.l0_entries_sec = (SiftScopeSection) {0};
	pat_em.l0_nentries = 0;
	pat_em.pairs = NULL;
	pat_em.pair_ckpt_v2 = (SiftScopeSection) {0};
	pat_em.route_merge = false;
	pat_em.member_postings = (SiftScopeSection) {0};
	pat_em.entity_month = (SiftScopeSection) {0};
	pat_em.no_opt_streams = true;
	pst = sift_emit_stream_begin(NULL, &pat_wr, &pat_em, pool_inline, CurrentMemoryContext);
	if (use_opt)
		sift_emit_stream_set_opt(pst, &opt_wr);
	key_cx = sift_mem_allocset_create(CurrentMemoryContext, "scope patch key");
	for (uint32 ip = 0; ip < job->nplans; ip++)
	{
		const SiftKeyPlan *pl = &job->plans[ip];
		const SiftScopeL2Root *f = NULL;
		SiftScopeL2Root fbuf = {0};
		SiftKeyPlan kp = *pl;
		MemoryContext prev_cx = MemoryContextSwitchTo(key_cx);

		while (fresh_ik < fresh->hdr.nkeys)
		{
			const SiftScopeL2Root *cand = sift_scope_root_at(fresh, fresh_ik, &fbuf);

			if (cand->scope_key >= pl->key)
			{
				if (cand->scope_key == pl->key)
					f = cand;
				break;
			}
			fresh_ik++;
		}
		sift_refresh_kept_load(job, &kp);
		if (f == NULL && pl->ndrop == 0 && pl->kept_cube == NULL)
			sift_join_rec_copy_stream(pst, old, pl->old_ord, pl->old, NULL, NULL);
		else
			(void) sift_refresh_join_key_stream(pst, job, fresh, &kp, pl->old_ord, f, wide, NULL, NULL);
		MemoryContextSwitchTo(prev_cx);
		MemoryContextReset(key_cx);
	}
	MemoryContextDelete(key_cx);
	if (use_opt)
		sift_emit_stream_set_opt(pst, NULL);
	sift_emit_stream_finish(pst, &pat_em);
	pat_sec = sift_scpool_section(&pat_pool);
	if (!sift_scope_meta_open_range(&patched, &pat_sec, 0) ||
		patched.hdr.nkeys != job->nplans ||
		!sift_scope_topk_can_append(old, patched.topk.len) ||
		!read_sec_footer(&old->l1, sizeof(SiftScopeL1Node), &old_nnodes, &old_l1_roff, &old_l1_pool, &old_l1_off64) ||
		!read_sec_footer(&patched.l1, sizeof(SiftScopeL1Node), &pat_nnodes, &pat_l1_roff, &pat_l1_pool, &pat_l1_off64) ||
		!read_sec_footer(&old->l2, sizeof(SiftScopeL2Root), &old_nl2, &old_l2_roff, &old_l2_pool, NULL) ||
		!read_sec_footer(&patched.l2, sizeof(SiftScopeL2Root), &pat_nl2, &pat_l2_roff, &pat_l2_pool, NULL) ||
		old_l1_off64 || pat_l1_off64 ||
		old_l1_pool + pat_l1_pool + 64 > UINT32_MAX ||
		old_l2_pool + pat_l2_pool + 64 > UINT32_MAX)
	{
		if (use_opt)
			sift_opt_writers_close(&opt_wr, false);
		sift_scope_meta_close(&patched);
		sift_scpool_close(&pat_pool);
		return false;
	}

	sift_emit_l0_section(out, dir, &nsec, em, &l0_off64);

	/* 2. SEC_SCOPE_L1 */
	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_L1);
	if (old_l1_pool > 0)
		sift_scope_stream_range(out, &old->l1, 0, old_l1_pool);
	sift_scope_write_pad(out);
	l1_delta = out->len - s;
	if (pat_l1_pool > 0)
		sift_scope_stream_range(out, &patched.l1, 0, pat_l1_pool);
	pool = out->len - s;
	sift_scope_write_pad(out);
	if (old_nnodes > 0)
		sift_scope_stream_range(out, &old->l1, old_l1_roff, (uint64) old_nnodes * sizeof(SiftScopeL1Node));
	for (uint32 j = 0; j < pat_nnodes; j++)
	{
		SiftScopeL1Node d;
		uint64		at;
		uint32		old_base;

		sift_scope_bytes_read(&patched.l1, pat_l1_roff + (uint64) j * sizeof(d), sizeof(d), &d);
		at = l1_delta + sift_scope_l1_base(&patched, &d);
		old_base = (d.flags & SIFT_L1_REL_OFF) != 0 ? 0 : d.ref_off;
		d.node_id = old_nnodes + j;
		d.key_ordinal = job->plans[d.key_ordinal].old_ord;
		d.flags = (d.flags & ~SIFT_L1_REL_OFF) | SIFT_L1_CELL_REL;
		d.ref_off = (uint32) at;
		if (d.bloom_len > 0)
			d.bloom_off = (uint32) (at + (d.bloom_off - old_base));
		d.all_cube_off = (uint32) (at + (d.all_cube_off - old_base));
		if (d.nmonths > 0)
			d.month_dir_off = (uint32) (at + (d.month_dir_off - old_base));
		if (d.day_len > 0)
			d.day_off = (uint32) (at + (d.day_off - old_base));
		if (d.excl_len > 0)
			d.excl_off = (uint32) (at + (d.excl_off - old_base));
		sift_scope_write(out, &d, sizeof(d));
	}
	sift_scope_write(out, (uint32[2]) {old_nnodes + pat_nnodes, 0}, 2 * sizeof(uint32));
	sift_scope_write(out, &pool, sizeof(pool));
	sift_emit_end_section(out, dir, &nsec, s);

	/* 3. SEC_SCOPE_TOPK */
	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_TOPK);
	sift_scope_topk_append_blocks(old, &patched.topk, out, &topk_flags, &topk_delta);
	dir[nsec].flags = topk_flags;
	sift_emit_end_section(out, dir, &nsec, s);

	/* 4. SEC_SCOPE_MONTHMAP */
	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_MONTHMAP);
	if (old->monthmap.len > 0)
		sift_scope_stream_range(out, &old->monthmap, 0, old->monthmap.len);
	sift_scope_write_pad(out);
	mm_delta = out->len - s;
	if (patched.monthmap.len > 0)
		sift_scope_stream_range(out, &patched.monthmap, 0, patched.monthmap.len);
	sift_emit_end_section(out, dir, &nsec, s);

	/* 5. SEC_SCOPE_L2 */
	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_L2);
	if (old_l2_pool > 0)
		sift_scope_stream_range(out, &old->l2, 0, old_l2_pool);
	sift_scope_write_pad(out);
	l2_delta = out->len - s;
	if (pat_l2_pool > 0)
		sift_scope_stream_range(out, &patched.l2, 0, pat_l2_pool);
	pool = out->len - s;
	sift_scope_write_pad(out);
	{
		uint32		cur = 0;

		for (uint32 ip = 0; ip < job->nplans; ip++)
		{
			const uint32 ord = job->plans[ip].old_ord;
			SiftScopeL2Root r;
			uint64		at;
			uint32		old_base, mdir_rel;

			if (ord > cur)
				sift_scope_stream_range(out, &old->l2, old_l2_roff + (uint64) cur * sizeof(r),
										(uint64) (ord - cur) * sizeof(r));
			sift_scope_bytes_read(&patched.l2, pat_l2_roff + (uint64) ip * sizeof(r), sizeof(r), &r);
			at = l2_delta + sift_scope_l2_base(&r);
			old_base = (r.flags & SIFT_L2_REL_OFF) != 0 ? 0 : r.all_cube_off;
			mdir_rel = r.month_dir_off - old_base;
			r.l1_first += old_nnodes;
			r.flags = (r.flags & ~SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
			r.all_cube_off = (uint32) at;
			if (r.nmonths > 0)
				r.month_dir_off = (uint32) (at + mdir_rel);
			r.reserved1[1] &= UINT64CONST(0xFFFFFFFF);
			if (r.flags & SIFT_L2_HAS_MONTHMAP)
			{
				const uint64 moff = sift_scope_monthmap_offset(&patched, &r) + mm_delta;

				r.monthmap_off = (uint32) moff;
				r.reserved1[1] = (r.reserved1[1] & ~UINT64CONST(0xFFFFFFFF)) | (moff >> 32);
			}
			if (r.flags & SIFT_L2_HAS_TOPK)
			{
				const uint64 toff = sift_scope_ring_offset(&r) + topk_delta;

				r.topk_off = (uint32) toff;
				r.reserved0 = (uint32) (toff >> 32);
			}
			sift_scope_write(out, &r, sizeof(r));
			cur = ord + 1;
		}
		if (cur < old_nl2)
			sift_scope_stream_range(out, &old->l2, old_l2_roff + (uint64) cur * sizeof(SiftScopeL2Root),
									(uint64) (old_nl2 - cur) * sizeof(SiftScopeL2Root));
	}
	sift_scope_write(out, (uint32[2]) {old_nl2, 0}, 2 * sizeof(uint32));
	sift_scope_write(out, &pool, sizeof(pool));
	sift_emit_end_section(out, dir, &nsec, s);

	/* 6 & 7. SEC_SCOPE_L2_YEAR & SEC_SCOPE_DAYBLOCKS */
	if (old->l2_year.len > 0 && patched.l2_year.len > 0)
		patch_desc_section(out, dir, &nsec, SEC_SCOPE_L2_YEAR, &old->l2_year, &patched.l2_year,
						   job, sizeof(SiftScopeYearCell), true);
	if (old->dayblocks.len > 0 && patched.dayblocks.len > 0)
		patch_desc_section(out, dir, &nsec, SEC_SCOPE_DAYBLOCKS, &old->dayblocks, &patched.dayblocks,
						   job, sizeof(SiftScopeDayBlockEntry), false);

	/* 8..16 + Trailer */
	hdr = em->hdr;
	hdr.flags = (wide ? hdr.flags | SIFT_SMETA_TOPK_WIDE : hdr.flags & ~SIFT_SMETA_TOPK_WIDE) |
		SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA;
	hdr.flags = (hdr.flags & ~(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64)) |
		(l0_off64 ? SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 : 0);
	nkeydir = (uint32) (old->keydir.len / sizeof(int64));
	keydir = palloc(Max((Size) nkeydir * sizeof(int64), 1));
	if (nkeydir > 0)
		sift_scope_bytes_read(&old->keydir, 0, (uint64) nkeydir * sizeof(int64), keydir);
	sift_scpool_init(&mp_pool, CurrentMemoryContext, pool_inline);
	if (!sift_mpost_refresh_merge(old, fresh, job, &mp_pool, &em->member_postings))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: malformed member postings section"));
	sift_emit_tail_sections(out, dir, &nsec, em, &hdr, old_nl2, old_nnodes + pat_nnodes, keydir, nkeydir, use_opt ? &opt_wr : NULL);
	sift_scpool_close(&mp_pool);
	pfree(keydir);
	sift_scope_meta_close(&patched);
	sift_scpool_close(&pat_pool);
	return true;
}
