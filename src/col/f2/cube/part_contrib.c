/*
 * col/f2/cube/part_contrib.c - partition ownership lookups and per-(key, partition)
 * full-shape contribution cubes (SEC_SCOPE_PART_OWNER, SEC_SCOPE_PART_CONTRIB).
 */
/* check-memory: allow-allocs entry directory follows multi-partition keys of one summary */
#include "core/host.h"

#include "core/bounds.h"
#include "core/cmp.h"
#include "core/tempfile.h"
#include "col/f2/cube/build_int.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/part_contrib.h"

#ifdef SIFT_TESTING
bool		sift_test_scope_fail_cold_contrib = false;
#endif

static void
pcontrib_ensure_excl(SiftKeyExcl **ex, SiftScopeShape shape)
{
	if (*ex != NULL) return;
	*ex = palloc(sizeof(SiftKeyExcl));
	sift_scube_init(&(*ex)->all, shape);
	sift_smonth_init(&(*ex)->months);
	sift_sday_init(&(*ex)->days);
}

static void
pcontrib_free_excl(SiftKeyExcl **ex)
{
	if (*ex == NULL) return;
	sift_scube_free(&(*ex)->all); sift_smonth_free(&(*ex)->months); sift_sday_free(&(*ex)->days);
	pfree(*ex); *ex = NULL;
}

static uint64
pcontrib_single_part_id(const SiftScopeMeta *m, const SiftScopeL2Root *r)
{
	const SiftScopeL1Node *nd;
	if (r == NULL || r->l1_count == 0)
		return 0;
	nd = sift_scope_node_at(m, r->l1_first, &(SiftScopeL1Node) {0});
	return sift_scope_node_part_id(m, nd);
}

static void
pcontrib_init_kept(SiftScopeShape shape, bool has_time,
				   SiftScopeCubeAcc **all, SiftScopeMonthTable **months, SiftScopeDayTable **days)
{
	if (*all != NULL)
		return;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcontrib_init_kept_visits, count));
	*all = palloc(sizeof(SiftScopeCubeAcc));
	sift_scube_init(*all, shape);
	if (has_time)
	{
		*months = palloc(sizeof(SiftScopeMonthTable));
		sift_smonth_init(*months);
		*days = palloc(sizeof(SiftScopeDayTable));
		sift_sday_init(*days);
	}
}

uint64
sift_scope_part_owner_at(const SiftScopeMeta *m, uint32 i)
{
	uint64		pid = 0;
	if (sift_scope_is_native_v3(m))
		return sift_v3_part_owner_at(m, i);
	if (!sift_scope_is_part_aligned(m) || i >= m->hdr.nparts)
		return 0;
	sift_scope_bytes_read(&m->part_owner, (uint64) i * sizeof(uint64), sizeof(uint64), &pid);
	return pid;
}

uint64
sift_scope_part_id_in(const SiftScopePartMapEntry *parts, const uint64 *owners, uint32 nparts, uint32 gidx)
{
	uint32		lo = 0,
				span = nparts;
	if (owners == NULL || span == 0)
		return 0;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, part_id_in_visits, count));
	while (span > 0)
	{
		uint32		half = span >> 1;
		uint32		mid = lo + half;

		if (parts[mid].base_granule_idx + parts[mid].ngranules <= gidx)
		{
			lo = mid + 1;
			span -= half + 1;
		}
		else
			span = half;
	}
	return lo < nparts ? owners[lo] : 0;
}

uint64
sift_scope_granule_part_id(const SiftScopeMeta *m, uint32 gidx)
{
	uint32		lo = 0,
				span;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, granule_part_id_visits, count));
	if (sift_scope_is_native_v3(m))
		return sift_v3_granule_part_id(m, (uint64) gidx);
	if (!sift_scope_is_part_aligned(m) || m->hdr.nparts == 0)
		return 0;
	span = m->hdr.nparts;
	while (span > 0)
	{
		uint32		half = span >> 1;
		uint32		mid = lo + half;
		SiftScopePartMapEntry pe;
		const SiftScopePartMapEntry *p = sift_scope_part_at(m, mid, &pe);

		if (p->base_granule_idx + p->ngranules <= gidx)
		{
			lo = mid + 1;
			span -= half + 1;
		}
		else
			span = half;
	}
	return lo < m->hdr.nparts ? sift_scope_part_owner_at(m, lo) : 0;
}

uint64
sift_scope_node_part_id(const SiftScopeMeta *m, const SiftScopeL1Node *nd)
{
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	if (!sift_scope_is_part_aligned(m) || nd == NULL || nd->nrefs == 0)
		return 0;
	SIFT_INVARIANT(nd->nrefs <= SIFT_SCOPE_L1_CAP, "scope part owner: node of %u refs", nd->nrefs);
	sift_scope_node_refs(m, nd, refs);
	return sift_scope_granule_part_id(m, refs[0].global_granule_idx);
}

bool
sift_u64_in_sorted(const uint64 *v, uint32 n, uint64 x)
{
	uint32		lo = 0,
				span = n;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, u64_in_sorted_visits, count));
	while (span > 0)
	{
		uint32		half = span >> 1;
		uint32		mid = lo + half;

		if (v[mid] < x)
		{
			lo = mid + 1;
			span -= half + 1;
		}
		else
			span = half;
	}
	return lo < n && v[lo] == x;
}

uint32
sift_u64_sort_dedup(uint64 *v, uint32 n)
{
	uint32		u = 0;
	if (n <= 1)
		return n;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, u64_sort_dedup_visits, count));
	qsort(v, n, sizeof(uint64), sift_cmp_u64);
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || v[u - 1] != v[i])
			v[u++] = v[i];
	return u;
}

void
sift_pcontrib_encode(const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months,
					 const SiftScopeDayTable *days, const SiftScopeCubeAcc *excl_all,
					 const SiftScopeMonthTable *excl_months, const SiftScopeDayTable *excl_days,
					 StringInfo out)
{
	SiftScopePartContribBlobHdr hdr = {0};
	SiftScopePartContribBounds bounds = {0};
	const bool	has_bounds = sift_pcontrib_fill_bounds(months, days, 0, 0, &bounds);
	const int	hdr_pos = out->len;
	int			mark;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcontrib_encode_visits, count));
	hdr.flags = has_bounds ? SIFT_PCONTRIB_FLAG_BOUNDS : 0;
	appendBinaryStringInfo(out, (const char *) &hdr, sizeof(hdr));
	if (has_bounds) appendBinaryStringInfo(out, (const char *) &bounds, sizeof(bounds));
	if (all != NULL && all->row_count > 0)
	{
		uint64 mrows = 0;
		if (months != NULL) for (uint32 i = 0; i < months->n; i++) mrows += months->e[i].cube.row_count;
		if (months == NULL || months->n == 0 || mrows != all->row_count)
		{
			mark = out->len; sift_scube_write(out, all); hdr.all_len = (uint32) (out->len - mark);
		}
	}
	if (months != NULL && months->n > 0)
	{
		mark = out->len;
		for (uint32 i = 0; i < months->n; i++)
		{
			const int32 mid = months->e[i].month_id;
			const int	len_pos = out->len + (int) sizeof(int32);
			uint32		clen = 0;

			if (months->e[i].cube.row_count == 0)
				continue;
			appendBinaryStringInfo(out, (const char *) &mid, sizeof(mid));
			appendBinaryStringInfo(out, (const char *) &clen, sizeof(clen));
			sift_scube_write(out, &months->e[i].cube);
			clen = (uint32) (out->len - (len_pos + (int) sizeof(clen)));
			memcpy(out->data + len_pos, &clen, sizeof(clen));
			hdr.nmonths++;
		}
		hdr.months_len = (uint32) (out->len - mark);
	}
	if (days != NULL && days->n > 0)
	{
		mark = out->len;
		sift_l1_days_write(days, out);
		hdr.days_len = (uint32) (out->len - mark);
	}
	if (excl_all != NULL && excl_all->row_count > 0)
	{
		SiftScopeDayTable empty_days = {0};

		mark = out->len;
		sift_l1_excl_write(excl_all, excl_months, excl_days != NULL ? excl_days : &empty_days, out);
		hdr.excl_len = (uint32) (out->len - mark);
	}
	sift_pcontrib_write_hdr(out, hdr_pos, &hdr, &bounds, has_bounds);
}

static void
pcontrib_encode_state(SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
					  SiftKeyExcl **excl, StringInfo out)
{
	sift_smonth_sort(months);
	sift_pcontrib_encode(all, months, NULL,
						 *excl != NULL ? &(*excl)->all : NULL,
						 *excl != NULL ? &(*excl)->months : NULL,
						 NULL, out);
	sift_scube_free(all);
	sift_smonth_free(months);
	pcontrib_free_excl(excl);
}

bool
sift_pcontrib_encode_l2(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ord, StringInfo out)
{
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftKeyExcl *excl = NULL;
	const bool	has_time = m->hdr.time_leaf >= 0;
	const bool	dual = (m->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;

	if (!sift_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, &all))
		return false;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcontrib_encode_l2_visits, count));
	sift_smonth_init(&months);
	if (has_time && r->nmonths > 0)
	{
		const uint64 dir_off = sift_scope_l2_month_dir_off(r);

		for (uint32 j = 0; j < r->nmonths; j++)
		{
			SiftScopeMonthCell cell;
			SiftScopeCubeAcc mc;

			sift_scope_bytes_read(&m->l2, dir_off + (uint64) j * sizeof(cell), sizeof(cell), &cell);
			if (!sift_scope_key_cube(m, r, cell.month_id, &mc))
			{
				sift_scube_free(&all);
				sift_smonth_free(&months);
				return false;
			}
			sift_smonth_merge_cube(&months, all.shape, cell.month_id, &mc, NULL);
			sift_scube_free(&mc);
		}
	}
	if (dual && m->excl.len > 0)
		sift_scope_excl_merge_key(m, ord, all.shape, &excl);
	pcontrib_encode_state(&all, &months, &excl, out);
	return true;
}

static bool
fold_months_blob(const char *p, uint32 months_len, uint32 nmonths, SiftScopeShape shape,
				 SiftScopeMonthTable *months, SiftScopeCubeAcc *all_out)
{
	uint32		pos = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_part_local, fold_months_blob_visits, count));
	for (uint32 i = 0; i < nmonths; i++)
	{
		int32 mid; uint32 clen; SiftScopeCubeAcc mc;
		if (pos + sizeof(mid) + sizeof(clen) > months_len) return false;
		memcpy(&mid, p + pos, sizeof(mid)); pos += sizeof(mid);
		memcpy(&clen, p + pos, sizeof(clen)); pos += sizeof(clen);
		if (pos + clen > months_len || !sift_scube_read(p + pos, clen, &mc)) return false;
		pos += clen;
		if (all_out != NULL) sift_scube_merge(all_out, &mc, NULL);
		if (months != NULL) sift_smonth_merge_cube(months, shape, mid, &mc, NULL);
		sift_scube_free(&mc);
	}
	return pos == months_len;
}

bool
sift_pcontrib_fold_blob(const char *bytes, uint32 len, SiftScopeShape shape,
						bool has_time, bool dual_excl,
						SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
						SiftScopeDayTable *days, SiftKeyExcl **excl)
{
	SiftScopePartContribBlobHdr hdr;
	uint32		pos = sizeof(hdr);

	if (len < sizeof(hdr))
		return false;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcontrib_fold_blob_visits, count));
	memcpy(&hdr, bytes, sizeof(hdr));
	pos = sift_pcontrib_hdr_size(&hdr);
	if (len < pos || (uint64) pos + hdr.all_len + hdr.months_len + hdr.days_len + hdr.excl_len != len)
		return false;
	if (hdr.all_len > 0)
	{
		SiftScopeCubeAcc c;

		if (!sift_scube_read(bytes + pos, hdr.all_len, &c))
			return false;
		sift_scube_merge(all, &c, NULL);
		sift_scube_free(&c);
		pos += hdr.all_len;
	}
	if (hdr.months_len > 0)
	{
		if (((has_time && months != NULL) || hdr.all_len == 0) &&
			!fold_months_blob(bytes + pos, hdr.months_len, hdr.nmonths, shape,
							  has_time ? months : NULL, hdr.all_len == 0 ? all : NULL))
			return false;
		pos += hdr.months_len;
	}
	if (hdr.days_len > 0)
	{
		if (has_time && days != NULL && !sift_l1_days_read(bytes + pos, hdr.days_len, days))
			return false;
		pos += hdr.days_len;
	}
	if (hdr.excl_len > 0 && dual_excl && excl != NULL)
	{
		SiftScopeCubeAcc ea;

		pcontrib_ensure_excl(excl, shape);
		if (!sift_l1_excl_fold(bytes + pos, hdr.excl_len, &ea, &(*excl)->months, &(*excl)->days))
			return false;
		sift_scube_merge(&(*excl)->all, &ea, NULL);
		sift_scube_free(&ea);
	}
	return true;
}

bool
sift_pcontrib_read_hdr(const SiftScopeSection *sec, SiftScopePartContribHdr *hdr)
{
	if (sec == NULL || sec->len < sizeof(*hdr))
		return false;
	sift_scope_bytes_read(sec, sec->len - sizeof(*hdr), sizeof(*hdr), hdr);
	return hdr->magic == SIFT_PART_CONTRIB_MAGIC &&
		hdr->dir_off + (uint64) hdr->nentries * sizeof(SiftScopePartContribEntry) + sizeof(*hdr) == sec->len;
}

void
sift_pcontrib_key_range(const SiftScopeSection *sec, const SiftScopePartContribHdr *hdr,
						uint32 key_ord, uint32 *lo_out, uint32 *hi_out)
{
	uint32		lo = 0,
				span = hdr->nentries;

	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcontrib_key_range_visits, count));
	while (span > 0)
	{
		uint32		half = span >> 1;
		uint32		mid = lo + half;
		SiftScopePartContribEntry e;

		sift_scope_bytes_read(sec, hdr->dir_off + (uint64) mid * sizeof(e), sizeof(e), &e);
		if (e.key_ord < key_ord)
		{
			lo = mid + 1;
			span -= half + 1;
		}
		else
			span = half;
	}
	*lo_out = lo;
	while (lo < hdr->nentries)
	{
		SiftScopePartContribEntry e;

		sift_scope_bytes_read(sec, hdr->dir_off + (uint64) lo * sizeof(e), sizeof(e), &e);
		if (e.key_ord != key_ord)
			break;
		lo++;
	}
	*hi_out = lo;
}

bool
sift_pcontrib_load_cold(const SiftScopeMeta *old, const SiftScopeL2Root *r, uint32 old_ord,
						const uint64 *dirty_parts, uint32 ndirty_parts, SiftScopeShape shape,
						SiftScopeCubeAcc **kept_all, SiftScopeMonthTable **kept_months,
						SiftScopeDayTable **kept_days, SiftKeyExcl **kept_excl)
{
	const bool	has_time = old->hdr.time_leaf >= 0;
	const bool	dual = (old->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
	const SiftScopeSection *blob_sec = NULL;
	uint64		dir_off = 0;
	bool		is_v3 = false;
	uint32		lo = 0, hi = 0;

	*kept_all = NULL;
	*kept_months = NULL;
	*kept_days = NULL;
	*kept_excl = NULL;
	if (!sift_scope_is_part_aligned(old) || r == NULL)
		return false;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcontrib_load_cold_visits, count));
	sift_v3_contrib_span(old, old_ord, &blob_sec, &dir_off, &is_v3, &lo, &hi);
	if (lo == hi)
	{
		if (!sift_shape_needs_pcontrib(shape))
		{
			if (!sift_pcontrib_fold_cold_l1(old, r, dirty_parts, ndirty_parts, shape, true, has_time, dual,
											kept_all, kept_months, kept_days, kept_excl))
				return false;
		}
		else
		{
			const uint64 pid = pcontrib_single_part_id(old, r);
			StringInfoData buf;
			bool		ok;

			if (pid == 0 || sift_u64_in_sorted(dirty_parts, ndirty_parts, pid))
				return true;
			initStringInfo(&buf);
			ok = sift_pcontrib_encode_l2(old, r, old_ord, &buf);
			if (ok)
			{
				pcontrib_init_kept(shape, has_time, kept_all, kept_months, kept_days);
				ok = sift_pcontrib_fold_blob(buf.data, (uint32) buf.len, shape, has_time, dual,
											 *kept_all, *kept_months, *kept_days, kept_excl);
			}
			pfree(buf.data);
			if (ok && has_time)
				ok = sift_pcontrib_fold_cold_l1(old, r, dirty_parts, ndirty_parts, shape, false, true, dual,
												kept_all, kept_months, kept_days, kept_excl);
			if (!ok)
				return false;
		}
	}
	else
	{
		bool		any_blob_days = false;

		for (uint32 i = lo; i < hi; i++)
		{
			SiftScopePartContribEntry e;
			char	   *owned = NULL;
			const char *bytes;
			SiftScopePartContribBlobHdr bhdr;
			bool		ok;

			sift_v3_contrib_entry_at(old, is_v3, dir_off, i, &e.part_id, &e.cube_off, &e.cube_len);
			if (sift_u64_in_sorted(dirty_parts, ndirty_parts, e.part_id))
				continue;
			pcontrib_init_kept(shape, has_time, kept_all, kept_months, kept_days);
			if (!sift_scope_bytes_fit(blob_sec, e.cube_off, e.cube_len))
				return false;
			bytes = sift_scope_bytes_view(blob_sec, e.cube_off, e.cube_len, &owned);
			if (e.cube_len >= sizeof(bhdr))
			{
				memcpy(&bhdr, bytes, sizeof(bhdr));
				if (bhdr.days_len > 0)
					any_blob_days = true;
			}
			ok = sift_pcontrib_fold_blob(bytes, e.cube_len, shape, has_time, dual,
										 *kept_all, *kept_months, *kept_days, kept_excl);
			if (owned != NULL)
				pfree(owned);
			if (!ok)
				return false;
		}
		if (has_time && !any_blob_days && *kept_all != NULL &&
			!sift_pcontrib_fold_cold_l1(old, r, dirty_parts, ndirty_parts, shape, false, true, dual,
										kept_all, kept_months, kept_days, kept_excl))
			return false;
	}
	if (*kept_months != NULL) sift_smonth_sort(*kept_months);
	if (*kept_days != NULL) sift_sday_sort(*kept_days);
	if (*kept_excl != NULL) { sift_smonth_sort(&(*kept_excl)->months); sift_sday_sort(&(*kept_excl)->days); }
	return true;
}

static int
pcontrib_entry_cmp(const void *a, const void *b)
{
	const SiftScopePartContribEntry *x = a, *y = b;

	if (x->key_ord != y->key_ord) return x->key_ord < y->key_ord ? -1 : 1;
	if (x->part_id != y->part_id) return x->part_id < y->part_id ? -1 : 1;
	return x->cube_off < y->cube_off ? -1 : x->cube_off > y->cube_off;
}

static void pcw_close_pool(SiftScopePool *p, void (*fn) (BufFile *volatile *)) { fn(&p->spill.file); fn(&p->spill.offsets); fn(&p->spill.flags); }
static void pcw_pools_close_files(SiftPcwPools *p, void (*fn) (BufFile *volatile *))
{
	pcw_close_pool(&p->blob_pool, fn); pcw_close_pool(&p->dir_pool, fn);
	pcw_close_pool(&p->entry_sort.pool[0], fn); pcw_close_pool(&p->entry_sort.pool[1], fn);
}
static void pcw_pools_reset_cb(void *arg) { pcw_pools_close_files(arg, sift_buffile_close_unwind); }

void
sift_pcw_init_budget(SiftPartContribWriter *w, MemoryContext cx, uint64 pool_inline, SiftScopePoolBudget *budget)
{
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcw_init_budget_visits, count));
	memset(w, 0, sizeof(*w)); w->cx = cx; w->pool_inline = pool_inline;
	w->own_cx = sift_mem_allocset_exact_create(cx, "scope pcontrib");
	w->p = MemoryContextAllocZero(w->own_cx, sizeof(*w->p));
	w->p->reset_cb = (MemoryContextCallback) {.func = pcw_pools_reset_cb, .arg = w->p};
	MemoryContextRegisterResetCallback(w->own_cx, &w->p->reset_cb);
	if (budget == NULL) { w->local_budget = (SiftScopePoolBudget) {.limit = Max(pool_inline, (uint64) BLCKSZ)}; budget = &w->local_budget; }
	sift_scpool_init(&w->p->blob_pool, w->own_cx, pool_inline);
	sift_scpool_attach_budget(&w->p->blob_pool, budget);
	sift_scsort_init(&w->p->entry_sort, w->own_cx, budget, sizeof(SiftScopePartContribEntry), pcontrib_entry_cmp, false);
	w->inited = true;
}
void sift_pcw_init(SiftPartContribWriter *w, MemoryContext cx, uint64 pool_inline) { sift_pcw_init_budget(w, cx, pool_inline, NULL); }
void sift_pcw_close(SiftPartContribWriter *w)
{
	if (!w->inited) return;
	if (w->p != NULL) { sift_scpool_close(&w->p->blob_pool); sift_scsort_close(&w->p->entry_sort); }
	if (w->own_cx != NULL) MemoryContextDelete(w->own_cx);
	memset(w, 0, sizeof(*w));
}
void sift_pcw_abort(SiftPartContribWriter *w) { if (w->inited && w->p != NULL) pcw_pools_close_files(w->p, sift_buffile_close_unwind); }
static void
pcw_push_entry(SiftPartContribWriter *w, uint32 key_ord, uint64 part_id, uint64 off, uint32 len)
{
	SiftScopePartContribEntry e = {.key_ord = key_ord, .cube_len = len, .part_id = part_id, .cube_off = off};
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcw_push_entry_visits, count));
	sift_scsort_put(&w->p->entry_sort, &e); w->nentries++;
}
void sift_pcw_add_bytes(SiftPartContribWriter *w, uint32 key_ord, uint64 part_id, const char *bytes, uint32 len)
{
	const uint64 off = w->p->blob_pool.len;
	if (len == 0 || part_id == 0) return;
	sift_scpool_append(&w->p->blob_pool, bytes, len); pcw_push_entry(w, key_ord, part_id, off, len);
}
void sift_pcw_copy_section(SiftPartContribWriter *w, uint32 key_ord, uint64 part_id, const SiftScopeSection *sec, uint64 off, uint32 len)
{
	const uint64 dst_off = w->p->blob_pool.len;
	if (len == 0 || part_id == 0) return;
	sift_scpool_append_section(&w->p->blob_pool, sec, off, len); pcw_push_entry(w, key_ord, part_id, dst_off, len);
}

void
sift_pcw_copy_key_filtered(SiftPartContribWriter *w, uint32 dst_ord,
						   const SiftScopeMeta *src, const SiftScopeL2Root *src_root, uint32 src_ord,
						   const uint64 *skip_parts, uint32 nskip)
{
	const SiftScopeSection *blob_sec = NULL;
	uint64		dir_off = 0;
	bool		is_v3 = false;
	uint32		lo = 0,
				hi = 0;

	if (!sift_scope_is_part_aligned(src) || src_root == NULL)
		return;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcw_copy_key_filtered_visits, count));
	sift_v3_contrib_span(src, src_ord, &blob_sec, &dir_off, &is_v3, &lo, &hi);
	if (lo == hi)
	{
		const uint64 pid = pcontrib_single_part_id(src, src_root);
		StringInfoData buf;

		if (pid == 0 || sift_u64_in_sorted(skip_parts, nskip, pid))
			return;
		initStringInfo(&buf);
		if (sift_pcontrib_encode_l2(src, src_root, src_ord, &buf))
			sift_pcw_add_bytes(w, dst_ord, pid, buf.data, (uint32) buf.len);
		pfree(buf.data);
		return;
	}
	for (uint32 i = lo; i < hi; i++)
	{
		uint64		pid, cube_off;
		uint32		cube_len;

		sift_v3_contrib_entry_at(src, is_v3, dir_off, i, &pid, &cube_off, &cube_len);
		if (!sift_u64_in_sorted(skip_parts, nskip, pid))
			sift_pcw_copy_section(w, dst_ord, pid, blob_sec, cube_off, cube_len);
	}
}

static SiftScopePartContribEntry
pcw_sorted_at(const SiftScopeSection *sorted, uint32 i)
{
	SiftScopePartContribEntry e;

	sift_scope_bytes_read(sorted, (uint64) i * sizeof(e), sizeof(e), &e);
	return e;
}

static uint32
pcw_key_span(const SiftScopeSection *sorted, uint32 n, uint32 i, bool *multi)
{
	const SiftScopePartContribEntry first = pcw_sorted_at(sorted, i);

	*multi = false;
	while (++i < n)
	{
		const SiftScopePartContribEntry e = pcw_sorted_at(sorted, i);

		if (e.key_ord != first.key_ord)
			break;
		*multi |= e.part_id != first.part_id;
	}
	return i;
}

static void
pcw_merge_group(SiftScopePool *dst, const SiftScopeSection *src_sec, const SiftScopeSection *sorted,
				uint32 g_lo, uint32 g_hi, SiftScopeShape shape, bool has_time, bool dual_excl,
				MemoryContext merge_cx, SiftScopePartContribEntry *out_entry)
{
	MemoryContext old = MemoryContextSwitchTo(merge_cx);
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftKeyExcl *excl = NULL;
	StringInfoData buf;
	const SiftScopePartContribEntry first = pcw_sorted_at(sorted, g_lo);
	const uint64 off = dst->len;

	sift_scube_init(&all, shape);
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcw_merge_group_visits, count));
	sift_smonth_init(&months);
	for (uint32 i = g_lo; i < g_hi; i++)
	{
		const SiftScopePartContribEntry e = pcw_sorted_at(sorted, i);
		char	   *owned = NULL;
		const char *bytes = sift_scope_bytes_view(src_sec, e.cube_off, e.cube_len, &owned);

		SIFT_INVARIANT(sift_pcontrib_fold_blob(bytes, e.cube_len, shape, has_time, dual_excl,
											   &all, &months, NULL, &excl),
					   "scope part contrib: damaged contribution blob");
		if (owned != NULL)
			pfree(owned);
	}
	initStringInfo(&buf);
	pcontrib_encode_state(&all, &months, &excl, &buf);
	sift_scpool_append(dst, buf.data, (uint64) buf.len);
	*out_entry = (SiftScopePartContribEntry) {
		.key_ord = first.key_ord,
		.cube_len = (uint32) buf.len,
		.part_id = first.part_id,
		.cube_off = off
	};
	MemoryContextSwitchTo(old);
	MemoryContextReset(merge_cx);
}

void
sift_pcw_finish(SiftPartContribWriter *w, SiftScopeShape shape, bool has_time, bool dual_excl,
				bool drop_single_part, SiftScopeSection *out_sec)
{
	uint32		out_n = 0;
	SiftScopeSection sorted, pool_sec, dir_sec;
	SiftScopePartContribHdr hdr;
	MemoryContext old_cx = w->own_cx, dst_cx, merge_cx;
	SiftPcwPools *old_p = w->p, *dst_p;
	uint32		n;

	*out_sec = (SiftScopeSection) {0};
	if (!w->inited || w->nentries == 0)
		return;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcw_finish_visits, count));
	sorted = sift_scsort_finish(&old_p->entry_sort);
	n = (uint32) (sorted.len / sizeof(SiftScopePartContribEntry));
	pool_sec = sift_scpool_section(&old_p->blob_pool);
	dst_cx = sift_mem_allocset_exact_create(w->cx, "scope pcontrib");
	dst_p = MemoryContextAllocZero(dst_cx, sizeof(*dst_p));
	dst_p->reset_cb = (MemoryContextCallback) {.func = pcw_pools_reset_cb, .arg = dst_p};
	MemoryContextRegisterResetCallback(dst_cx, &dst_p->reset_cb);
	sift_scpool_init(&old_p->dir_pool, old_cx, w->pool_inline);
	sift_scpool_attach_budget(&old_p->dir_pool, old_p->entry_sort.budget);
	sift_scpool_init(&dst_p->blob_pool, dst_cx, w->pool_inline);
	sift_scpool_attach_budget(&dst_p->blob_pool, old_p->entry_sort.budget);
	merge_cx = sift_mem_allocset_exact_create(old_cx, "scope pcontrib merge");
	for (uint32 i = 0; i < n;)
	{
		bool multi;
		const uint32 end = pcw_key_span(&sorted, n, i, &multi);

		if (drop_single_part && !multi)
			i = end;
		while (i < end)
		{
			SiftScopePartContribEntry e = pcw_sorted_at(&sorted, i);
			uint32 next = i + 1;

			while (next < end && pcw_sorted_at(&sorted, next).part_id == e.part_id)
				next++;
			if (next == i + 1)
			{
				const uint64 off = dst_p->blob_pool.len;

				sift_scpool_append_section(&dst_p->blob_pool, &pool_sec, e.cube_off, e.cube_len);
				e.cube_off = off;
			}
			else
				pcw_merge_group(&dst_p->blob_pool, &pool_sec, &sorted, i, next, shape, has_time, dual_excl, merge_cx, &e);
			sift_scpool_append(&old_p->dir_pool, &e, sizeof(e));
			out_n++;
			i = next;
		}
	}
	sift_scpool_close(&old_p->blob_pool);
	sift_scsort_close(&old_p->entry_sort);
	w->p = dst_p;
	w->own_cx = dst_cx;
	if (out_n > 0)
	{
		hdr = (SiftScopePartContribHdr) {.magic = SIFT_PART_CONTRIB_MAGIC, .nentries = out_n, .dir_off = dst_p->blob_pool.len};
		dir_sec = sift_scpool_section(&old_p->dir_pool);
		sift_scpool_append_section(&dst_p->blob_pool, &dir_sec, 0, dir_sec.len);
		sift_scpool_append(&dst_p->blob_pool, &hdr, sizeof(hdr));
		*out_sec = sift_scpool_section(&dst_p->blob_pool);
	}
	sift_scpool_close(&old_p->dir_pool);
	MemoryContextDelete(old_cx);
}

void
sift_sbld_pcontrib_flush_key(SiftScopeBuild *b, KeyAcc *k)
{
	const bool	has_excl = k->excl != NULL && k->excl->all.row_count > 0;
	StringInfoData buf;

	if (!sift_sbld_track_pcontrib(b) || k->open_part_id == 0)
		return;
	if (k->l2_all.row_count == 0 && !has_excl)
		return;
	if (!b->pcw.inited)
		sift_pcw_init_budget(&b->pcw, b->run_cx, temp_file_limit == 0 ? b->l1pool.limit : Min(b->l1pool.limit, (uint64) SIFT_SCOPE_SPILL_BLK), b->pool_budget);
	sift_smonth_sort(&k->l2_months);
	if (has_excl)
		sift_smonth_sort(&k->excl->months);
	initStringInfo(&buf);
	/* Days stay in L1 nodes (full-shape) so omitting them avoids disk bloat and drop_l2 double-counting. */
	sift_pcontrib_encode(&k->l2_all, &k->l2_months, NULL,
						 has_excl ? &k->excl->all : NULL,
						 has_excl ? &k->excl->months : NULL,
						 NULL, &buf);
	sift_pcw_add_bytes(&b->pcw, k->ord, k->open_part_id, buf.data, (uint32) buf.len);
	pfree(buf.data);
	sift_scube_free(&k->l2_all); sift_scube_init(&k->l2_all, b->spec.shape);
	sift_smonth_free(&k->l2_months); sift_smonth_init(&k->l2_months);
	if (k->excl != NULL)
	{
		sift_scube_free(&k->excl->all); sift_scube_init(&k->excl->all, b->spec.shape);
		sift_smonth_free(&k->excl->months); sift_smonth_init(&k->excl->months);
		if (k->excl->days.n == 0 && k->spill.file < 0)
			sift_sbld_excl_free(&k->excl);
	}
	k->pcontrib_flushed = true;
}

bool
sift_sbld_pcontrib_fold_key(SiftScopeBuild *b, KeyAcc *k, SiftPartContribWriter *out_pcw, uint32 key_ord)
{
	uint32		lo = 0,
				hi = 0;
	const bool	has_time = b->spec.time_leaf >= 0;
	const bool	dual = (b->spec.flags & SIFT_SMETA_DUAL_EXCL) != 0;

	if (!b->pcw_ready)
		return false;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, sbld_pcontrib_fold_key_visits, count));
	sift_pcontrib_key_range(&b->pcw_sec, &b->pcw_hdr, k->ord, &lo, &hi);
	if (lo == hi)
		return false;
	for (uint32 i = lo; i < hi; i++)
	{
		SiftScopePartContribEntry e;
		char	   *owned = NULL;
		const char *bytes;
		SiftKeyExcl *ex = NULL;

		sift_scope_bytes_read(&b->pcw_sec, b->pcw_hdr.dir_off + (uint64) i * sizeof(e), sizeof(e), &e);
		bytes = sift_scope_bytes_view(&b->pcw_sec, e.cube_off, e.cube_len, &owned);
		SIFT_INVARIANT(sift_pcontrib_fold_blob(bytes, e.cube_len, b->spec.shape, has_time, dual,
											   &k->l2_all, &k->l2_months, &k->l2_days, &ex),
					   "scope build: damaged partition contribution");
		if (owned != NULL)
			pfree(owned);
		if (ex != NULL)
		{
			sift_sbld_ensure_excl(b, k);
			sift_scube_merge(&k->excl->all, &ex->all, NULL);
			sift_smonth_merge(&k->excl->months, b->spec.shape, &ex->months, NULL);
			sift_sday_merge(&k->excl->days, b->spec.shape, &ex->days, NULL);
			pcontrib_free_excl(&ex);
		}
		if (out_pcw != NULL && hi - lo >= 2)
			sift_pcw_copy_section(out_pcw, key_ord, e.part_id, &b->pcw_sec, e.cube_off, e.cube_len);
	}
	sift_smonth_sort(&k->l2_months);
	sift_sday_sort(&k->l2_days);
	if (k->excl != NULL)
	{
		sift_smonth_sort(&k->excl->months);
		sift_sday_sort(&k->excl->days);
	}
	return out_pcw != NULL && hi - lo >= 2;
}

void
sift_sbld_part_switch(SiftScopeBuild *b, KeyAcc *k)
{
	if (!b->has_part_ids || b->cur_part_id == 0)
		return;
	if (k->open_part_id == 0) { k->open_part_id = b->cur_part_id; return; }
	if (k->open_part_id == b->cur_part_id)
		return;
	b->multi_part_ids = true;
	sift_sbld_flush_l1(b, k, false);
	sift_sbld_pcontrib_flush_key(b, k);
	k->open_part_id = b->cur_part_id;
}

void
sift_sbld_pcontrib_prepare(SiftScopeBuild *b, SiftPartContribWriter *out_pcw, uint64 pool_limit)
{
	const bool	has_time = b->spec.time_leaf >= 0;
	const bool	dual = (b->spec.flags & SIFT_SMETA_DUAL_EXCL) != 0;

	memset(out_pcw, 0, sizeof(*out_pcw));
	if (!b->pcw.inited)
		return;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, sbld_pcontrib_prepare_visits, count));
	if (b->nruns == 0)
	{
		MemoryContext old = MemoryContextSwitchTo(b->acc_cx);

		for (uint32 i = 0; i < b->nactive; i++)
		{
			KeyAcc	   *k = b->keys[i];

			if (!k->pcontrib_flushed)
				continue;
			if (k->nrefs > 0)
				sift_sbld_flush_l1(b, k, true);
			sift_sbld_pcontrib_flush_key(b, k);
		}
		MemoryContextSwitchTo(old);
	}
	sift_pcw_finish(&b->pcw, b->spec.shape, has_time, dual, false, &b->pcw_sec);
	b->pcw_ready = sift_pcontrib_read_hdr(&b->pcw_sec, &b->pcw_hdr);
	if (b->pcw_ready)
		sift_pcw_init_budget(out_pcw, b->run_cx, temp_file_limit == 0 ? pool_limit : Min(pool_limit, (uint64) SIFT_SCOPE_SPILL_BLK), b->pool_budget);
}

void
sift_pcontrib_merge_sources(const SiftScopeMergeJob *job, SiftPartContribWriter *pcw,
							uint64 pool_limit, SiftScopeSection *out_sec)
{
	uint32	   *pos;
	uint32		dst_ord = 0;
	const SiftScopeMeta *m0 = job->src[0].meta;
	const bool	has_time = job->spec->time_leaf >= 0;
	const bool	dual = (m0->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
	const bool	has_multi = (job->part_ids != NULL && sift_part_ids_has_multi(job->part_ids, job->nparts)) ||
		(job->spec->source != NULL && job->spec->source->multi_part_ids);
	uint64		total_keys = 0;

	*out_sec = (SiftScopeSection) {0};
	if (job->nsrc == 0 || (m0->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) == 0 ||
		!sift_shape_needs_pcontrib(job->spec->shape) || !has_multi)
		return;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, pcontrib_merge_sources_visits, count));
	for (uint32 s = 0; s < job->nsrc; s++)
		total_keys += job->src[s].meta->hdr.nkeys;
	pos = palloc0(sizeof(uint32) * job->nsrc);
	sift_pcw_init_budget(pcw, CurrentMemoryContext, pool_limit, job->spec->pool_budget);
	for (uint64 step = 0; step < total_keys; step++)
	{
		bool		have = false;
		int64		min_key = 0;

		for (uint32 s = 0; s < job->nsrc; s++)
		{
			const SiftScopeMeta *m = job->src[s].meta;
			const SiftScopeL2Root *r;

			if (pos[s] >= m->hdr.nkeys)
				continue;
			r = sift_scope_root_at(m, pos[s], &(SiftScopeL2Root) {0});
			if (!have || r->scope_key < min_key)
				min_key = r->scope_key, have = true;
		}
		if (!have)
			break;
		for (uint32 s = 0; s < job->nsrc; s++)
		{
			const SiftScopeMeta *m = job->src[s].meta;
			SiftScopeL2Root rbuf;
			const SiftScopeL2Root *r;

			if (pos[s] >= m->hdr.nkeys)
				continue;
			r = sift_scope_root_at(m, pos[s], &rbuf);
			if (r->scope_key == min_key)
				sift_pcw_copy_key_filtered(pcw, dst_ord, m, r, pos[s]++, NULL, 0);
		}
		dst_ord++;
	}
	pfree(pos);
	sift_pcw_finish(pcw, job->spec->shape, has_time, dual, true, out_sec);
}

bool
sift_refresh_all_parts_dirty(const SiftRefreshJob *job)
{
	if (job->part_ids == NULL) return true;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, refresh_all_parts_dirty_visits, count));
	for (uint32 i = 0; i < job->nparts; i++)
		if (job->parts[i].part_gen != 0 && !sift_u64_in_sorted(job->dirty_part_ids, job->ndirty_part_ids, job->part_ids[i]))
			return false;
	return true;
}

bool
sift_plan_drops_part_local(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, SiftKeyPlan *p, bool force_local)
{
	uint64	   *node_pids, *dparts;
	uint32		ndparts = 0, ncold = 0;
	if (!sift_scope_is_part_aligned(old) || p->old == NULL || p->old->l1_count == 0) return false;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, plan_drops_part_local_visits, count));
	node_pids = palloc(sizeof(uint64) * p->old->l1_count);
	dparts = palloc(sizeof(uint64) * p->old->l1_count);
	for (uint32 i = 0; i < p->old->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		const uint64 pid = sift_scope_node_part_id(old, nd);
		if (pid == 0) goto fail;
		node_pids[i] = pid;
		if (p->dirty_node[i] || (p->dirty_refs != NULL && p->dirty_refs[i] != 0))
			dparts[ndparts++] = pid;
	}
	if (ndparts == 0) goto fail;
	ndparts = sift_u64_sort_dedup(dparts, ndparts);
	for (uint32 i = 0; i < p->old->l1_count; i++)
		ncold += !sift_u64_in_sorted(dparts, ndparts, node_pids[i]);
	if (ncold == 0 && !force_local) goto fail;
	if ((old->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && ncold > 0)
	{
		SiftScopeCubeAcc *kc = NULL; SiftScopeMonthTable *km = NULL;
		SiftScopeDayTable *kd = NULL; SiftKeyExcl *ke = NULL;

#ifdef SIFT_TESTING
		if (sift_test_scope_fail_cold_contrib) goto fail;
#endif
		if (!sift_pcontrib_load_cold(old, p->old, p->old_ord, dparts, ndparts, spec->shape, &kc, &km, &kd, &ke))
		{
			if (kc != NULL) { sift_scube_free(kc); pfree(kc); }
			if (km != NULL) { sift_smonth_free(km); pfree(km); }
			if (kd != NULL) { sift_sday_free(kd); pfree(kd); }
			if (ke != NULL) pcontrib_free_excl(&ke);
			goto fail;
		}
		p->kept_cube = kc; p->kept_months = km; p->kept_days = kd; p->kept_excl = ke;
	}
	for (uint32 i = 0; i < p->old->l1_count; i++)
		if (sift_u64_in_sorted(dparts, ndparts, node_pids[i]))
		{
			p->dirty_node[i] = true;
			if (p->dirty_refs != NULL) p->dirty_refs[i] = 0;
		}
	pfree(node_pids);
	p->rebuilt_parts = dparts; p->nrebuilt_parts = ndparts;
	return true;
fail:
	pfree(node_pids); pfree(dparts); return false;
}
