/*
 * col/f2/cube/join_coal.c - level-1 node encoding and member-filter coalescing helpers
 * shared with join.c (same-origin + cross-origin exact, Bloom bitwise-OR, and fragmented
 * range fallback). Private to col/f2/cube/.
 */
/* check-memory: allow-allocs member/bloom scratch buffers are bounded to one L1 node (<= 64 granule refs) */
#include "core/host.h"
#include "core/bounds.h"

#include "core/bounds.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/part_contrib.h"

#define L1_JOIN_MEMBERS_CAP	4096

static inline bool
block_fits(uint32 base, uint32 blk_len, uint32 off, uint32 len)
{
	return off >= base && off - base <= blk_len && len <= blk_len - (off - base);
}

static inline SiftCoalMemMode
node_mem_mode(const SiftScopeL1Node *nd)
{
	if (nd->bloom_len == 0)
		return SIFT_COAL_MEM_RANGE;
	return (nd->flags & SIFT_L1_HAS_BLOOM) ? SIFT_COAL_MEM_BLOOM : SIFT_COAL_MEM_EXACT;
}

static inline bool
bloom_fits_density(uint64 members, uint32 bloom_len)
{
	return bloom_len >= 32 && (bloom_len % 32) == 0 && members * 5 <= (uint64) bloom_len * 8;
}

/* Popcount of a (or a | b when b != NULL); bloom_len is a multiple of 32 bytes */
static uint64
bloom_popcount(const char *a, const char *b, uint32 bloom_len)
{
	uint64		bits = 0;

	sift_phase_visit(sift_resource_id(scope_native_v3, bloom_popcount_visits, count));
	for (uint32 off = 0; off + sizeof(uint64) <= bloom_len; off += sizeof(uint64))
	{
		uint64		wa,
					wb = 0;

		memcpy(&wa, a + off, sizeof(wa));
		if (b != NULL)
			memcpy(&wb, b + off, sizeof(wb));
		bits += sift_pc64(wa | wb);
	}
	return bits;
}

/* Matches bloom_fits_density (5 bits/member -> expected fill 1 - exp(-8/5) ~= 0.798 <= 4/5) */
static inline bool
bloom_pop_fits(uint64 set_bits, uint32 bloom_len)
{
	return bloom_len >= 32 && (bloom_len % 32) == 0 && set_bits * 5 <= (uint64) bloom_len * 8 * 4;
}

/* Distinct member estimate from actual set bits so overlapping Bloom filters do not overcount */
static uint64
bloom_est_members(uint64 set_bits, uint32 bloom_len)
{
	const uint64 total = (uint64) bloom_len * 8;

	if (set_bits == 0)
		return 0;
	if (set_bits >= total)
		return total;
	return (uint64) (-((double) total / 8.0) * log(1.0 - (double) set_bits / (double) total) + 0.5);
}

void
sift_l1_encode_full_ex(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs,
					   const int64 *members, uint32 nmembers, const char *raw_bloom, uint32 raw_bloom_len,
					   const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days,
					   const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
					   const SiftScopeDayTable *excl_days, uint32 top2_min_rows)
{
	sift_phase_visit(sift_resource_id(scope_cube_pack, l1_encode_full_visits, count));
	d->nrefs = nrefs;
	d->row_count = all->row_count;
	d->time_min = all->has_time ? all->time_min : 0;
	d->time_max = all->has_time ? all->time_max : 0;
	d->ref_off = blk->len;
	sift_put_refs(blk, refs, nrefs);
	d->ref_len = blk->len - d->ref_off;
	if (members != NULL && nmembers > 0)
	{
		d->member_count = nmembers;
		if (nmembers <= SIFT_SCOPE_EXACT_MEMBERS)
		{
			d->bloom_off = blk->len;
			appendBinaryStringInfo(blk, (const char *) members, nmembers * sizeof(int64));
			d->bloom_len = nmembers * sizeof(int64);
		}
		else if (nmembers <= L1_JOIN_MEMBERS_CAP)
		{
			uint32		nb = sift_bloom_blocks(nmembers);
			char	   *bits = palloc0((Size) nb * 32);

			d->bloom_off = blk->len;
			for (uint32 i = 0; i < nmembers; i++)
				sift_bloom_add(bits, nb, members[i]);
			appendBinaryStringInfo(blk, bits, (Size) nb * 32);
			d->bloom_len = nb * 32;
			d->flags |= SIFT_L1_HAS_BLOOM;
			pfree(bits);
		}
	}
	else if (raw_bloom != NULL && raw_bloom_len > 0)
	{
		SIFT_INVARIANT((raw_bloom_len % 32) == 0, "scope join: invalid coalesced bloom length %u", raw_bloom_len);
		d->bloom_off = blk->len;
		appendBinaryStringInfo(blk, raw_bloom, (int) raw_bloom_len);
		d->bloom_len = raw_bloom_len;
		d->flags |= SIFT_L1_HAS_BLOOM;
	}
	d->all_cube_off = blk->len;
	sift_scube_write_ex(blk, all, NULL, top2_min_rows);
	d->all_cube_len = blk->len - d->all_cube_off;
	if (months->n > UINT16_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope level-1 month count %u exceeds %u limit", months->n, UINT16_MAX),
						errhint("Narrow the timestamp range per scope key.")));
	{
		bool		months_from_days = false;

		if (!sift_test_scope_force_dense && days != NULL && days->n > 0 && months->n > 0 &&
			all->shape.ndims == 0 && all->shape.nrollups == 0 && all->shape.ndsets == 0 &&
			!sift_mm_any(days->shape.float_meas) && all->row_count <= UINT32_MAX &&
			sift_scope_shape_equal(&days->shape, &months->e[0].cube.shape))
		{
			uint64		drows = 0,
						mrows = 0;
			bool		shape_ok = true;

			for (uint32 i = 0; i < days->n; i++)
				drows += days->e[i].row_count;
			for (uint32 i = 0; i < months->n; i++)
			{
				if (!sift_scope_shape_equal(&days->shape, &months->e[i].cube.shape))
				{
					shape_ok = false;
					break;
				}
				mrows += months->e[i].cube.row_count;
			}
			months_from_days = shape_ok && drows == mrows;
		}
		if (months_from_days)
		{
			d->nmonths = 0;
			d->month_dir_off = 0;
			d->flags |= SIFT_L1_MONTHS_FROM_DAYS;
		}
		else
		{
			d->nmonths = (uint16) months->n;
			if (d->nmonths > 0)
			{
				d->flags |= SIFT_L1_HAS_MONTHS;
				d->month_dir_off = sift_scope_write_months_ex(blk, months, d->all_cube_off, d->all_cube_len, NULL, top2_min_rows);
			}
		}
	}
	if (days != NULL && days->n > 0)
	{
		d->day_off = blk->len;
		sift_l1_days_write(days, blk);
		d->day_len = blk->len - d->day_off;
	}
	if (excl_all != NULL)
	{
		d->excl_off = blk->len;
		sift_l1_excl_write(excl_all, excl_months, excl_days, blk);
		d->excl_len = blk->len - d->excl_off;
	}
}

void
sift_l1_encode_full(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs,
					const int64 *members, uint32 nmembers, const char *raw_bloom, uint32 raw_bloom_len,
					const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days,
					const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
					const SiftScopeDayTable *excl_days)
{
	sift_l1_encode_full_ex(blk, d, refs, nrefs, members, nmembers, raw_bloom, raw_bloom_len,
						   all, months, days, excl_all, excl_months, excl_days,
						   sift_ext_top2_key_min(all->row_count));
}

/* Metadata check for coalescing two adjacent nodes (same-origin OR cross-origin, exact / Bloom OR / fragmented range fallback) */
bool
sift_join_coalescible_state(SiftCoalMemMode amode, uint32 arefs, uint32 abloom_len, uint64 amembers, const SiftScopeL1Node *b)
{
	const SiftCoalMemMode bmode = node_mem_mode(b);

	if ((b->flags & SIFT_L1_FULL_SHAPE) != 0)
		return false;
	if (arefs + b->nrefs > SIFT_SCOPE_L1_CAP)
		return false;
	if (arefs >= SIFT_SCOPE_L1_MIN && b->nrefs >= SIFT_SCOPE_L1_MIN)
		return false;
	/* Always coalesce when both sides (or the growing run) are fragmented under L1_MIN */
	if (arefs < SIFT_SCOPE_L1_MIN && b->nrefs < SIFT_SCOPE_L1_MIN)
		return true;
	if (amode == SIFT_COAL_MEM_RANGE)
		return arefs >= SIFT_SCOPE_L1_MIN ? true : bmode == SIFT_COAL_MEM_RANGE;
	if (amode == SIFT_COAL_MEM_EXACT && bmode == SIFT_COAL_MEM_EXACT)
		return true;
	if (amode == SIFT_COAL_MEM_BLOOM && bmode == SIFT_COAL_MEM_BLOOM)
		return abloom_len == b->bloom_len && bloom_fits_density(amembers + b->member_count, abloom_len);
	if (amode == SIFT_COAL_MEM_BLOOM && bmode == SIFT_COAL_MEM_EXACT)
		return bloom_fits_density(amembers + b->bloom_len / sizeof(int64), abloom_len);
	if (amode == SIFT_COAL_MEM_EXACT && bmode == SIFT_COAL_MEM_BLOOM)
		return bloom_fits_density(amembers + b->member_count, b->bloom_len);
	return false;
}

bool
sift_join_coalescible_pair(const SiftScopeL1Node *a, const SiftScopeL1Node *b)
{
	if (((a->flags | b->flags) & SIFT_L1_FULL_SHAPE) != 0)
		return false;
	return sift_join_coalescible_state(node_mem_mode(a), a->nrefs, a->bloom_len,
									   node_mem_mode(a) == SIFT_COAL_MEM_EXACT ? a->bloom_len / sizeof(int64) : a->member_count, b);
}

bool
sift_join_bloom_pair_candidate(SiftCoalMemMode amode, uint32 arefs, uint32 abloom_len, const SiftScopeL1Node *b)
{
	if ((b->flags & SIFT_L1_FULL_SHAPE) != 0)
		return false;
	if (arefs + b->nrefs > SIFT_SCOPE_L1_CAP)
		return false;
	if (arefs >= SIFT_SCOPE_L1_MIN && b->nrefs >= SIFT_SCOPE_L1_MIN)
		return false;
	return amode == SIFT_COAL_MEM_BLOOM && node_mem_mode(b) == SIFT_COAL_MEM_BLOOM &&
		abloom_len >= 32 && (abloom_len % 32) == 0 && abloom_len == b->bloom_len;
}

bool
sift_join_bloom_union_fits(const char *cbloom, uint32 cbloom_len, const SiftScopeL1Node *nd, const char *blk, uint32 blk_len)
{
	const uint32 base = (nd->flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd->ref_off;

	if (cbloom == NULL || nd->bloom_len != cbloom_len || node_mem_mode(nd) != SIFT_COAL_MEM_BLOOM)
		return false;
	SIFT_INVARIANT(block_fits(base, blk_len, nd->bloom_off, nd->bloom_len),
				   "scope join: level-1 member filter outside block");
	return bloom_pop_fits(bloom_popcount(cbloom, blk + (nd->bloom_off - base), cbloom_len), cbloom_len);
}

bool
sift_join_bloom_nodes_fit(const SiftScopeL1Node *a, const char *ablk, uint32 ablk_len,
						  const SiftScopeL1Node *b, const char *bblk, uint32 bblk_len)
{
	const uint32 abase = (a->flags & SIFT_L1_REL_OFF) != 0 ? 0 : a->ref_off;

	if (node_mem_mode(a) != SIFT_COAL_MEM_BLOOM)
		return false;
	SIFT_INVARIANT(block_fits(abase, ablk_len, a->bloom_off, a->bloom_len),
				   "scope join: level-1 member filter outside block");
	return sift_join_bloom_union_fits(ablk + (a->bloom_off - abase), a->bloom_len, b, bblk, bblk_len);
}

bool
sift_join_key_has_coalescible(const SiftScopeMeta *m, const SiftScopeL2Root *root)
{
	SiftScopeL1Node prev;

	if (root == NULL || root->l1_count <= 1)
		return false;
	prev = *sift_scope_node_at(m, root->l1_first, &(SiftScopeL1Node) {0});
	for (uint32 i = 1; i < root->l1_count; i++)
	{
		SiftScopeL1Node cur = *sift_scope_node_at(m, root->l1_first + i, &(SiftScopeL1Node) {0});

		if (sift_join_coalescible_pair(&prev, &cur) &&
			sift_scope_node_part_id(m, &prev) == sift_scope_node_part_id(m, &cur))
			return true;
		prev = cur;
	}
	return false;
}

void
sift_join_coal_fold_members(const SiftScopeL1Node *nd, const char *blk, uint32 blk_len, bool first,
							SiftCoalMemMode *mode, int64 **cmembers, uint32 *ncmembers, uint32 *cmembers_cap,
							char **cbloom, uint32 *cbloom_len, uint64 *cbloom_members)
{
	const SiftCoalMemMode nmode = node_mem_mode(nd);
	const uint32 old_base = (nd->flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd->ref_off;

	if (nmode == SIFT_COAL_MEM_RANGE)
	{
		*mode = SIFT_COAL_MEM_RANGE;
		return;
	}
	SIFT_INVARIANT(block_fits(old_base, blk_len, nd->bloom_off, nd->bloom_len),
				   "scope join: level-1 member filter outside block");
	if (first)
	{
		*mode = nmode;
		if (nmode == SIFT_COAL_MEM_EXACT)
		{
			uint32		nm = nd->bloom_len / (uint32) sizeof(int64);

			*cmembers_cap = Max(nm, (uint32) SIFT_SCOPE_EXACT_MEMBERS * 2);
			*cmembers = palloc(sizeof(int64) * (*cmembers_cap));
			memcpy(*cmembers, blk + (nd->bloom_off - old_base), nd->bloom_len);
			*ncmembers = nm;
		}
		else
		{
			uint64		pop;

			*cbloom_len = nd->bloom_len;
			*cbloom = palloc(nd->bloom_len);
			memcpy(*cbloom, blk + (nd->bloom_off - old_base), nd->bloom_len);
			pop = bloom_popcount(*cbloom, NULL, nd->bloom_len);
			*cbloom_members = Min((uint64) nd->member_count, bloom_est_members(pop, nd->bloom_len));
		}
		return;
	}
	if (*mode == SIFT_COAL_MEM_RANGE)
		return;
	if (*mode == SIFT_COAL_MEM_EXACT && nmode == SIFT_COAL_MEM_EXACT)
	{
		uint32		nm = nd->bloom_len / (uint32) sizeof(int64);

		if (*ncmembers + nm > *cmembers_cap)
		{
			while (*cmembers_cap < *ncmembers + nm)
				*cmembers_cap *= 2;
			*cmembers = repalloc(*cmembers, sizeof(int64) * (*cmembers_cap));
		}
		memcpy(*cmembers + *ncmembers, blk + (nd->bloom_off - old_base), nd->bloom_len);
		*ncmembers += nm;
	}
	else if (*mode == SIFT_COAL_MEM_EXACT && nmode == SIFT_COAL_MEM_BLOOM)
	{
		uint32		nb = nd->bloom_len / 32;
		char	   *tmp = palloc(nd->bloom_len);
		uint64		pop;

		memcpy(tmp, blk + (nd->bloom_off - old_base), nd->bloom_len);
		for (uint32 j = 0; j < *ncmembers; j++)
			sift_bloom_add(tmp, nb, (*cmembers)[j]);
		pop = bloom_popcount(tmp, NULL, nd->bloom_len);
		if (bloom_pop_fits(pop, nd->bloom_len))
		{
			*cbloom_len = nd->bloom_len;
			*cbloom = tmp;
			*cbloom_members = Min((uint64) *ncmembers + nd->member_count, bloom_est_members(pop, nd->bloom_len));
			*mode = SIFT_COAL_MEM_BLOOM;
		}
		else
		{
			pfree(tmp);
			*mode = SIFT_COAL_MEM_RANGE;
		}
	}
	else if (*mode == SIFT_COAL_MEM_BLOOM && nmode == SIFT_COAL_MEM_BLOOM)
	{
		const char *sb = blk + (nd->bloom_off - old_base);
		uint64		pop = nd->bloom_len == *cbloom_len ? bloom_popcount(*cbloom, sb, *cbloom_len) : UINT64_MAX;

		if (nd->bloom_len == *cbloom_len && bloom_pop_fits(pop, *cbloom_len))
		{
			for (uint32 b = 0; b < *cbloom_len; b++)
				(*cbloom)[b] |= sb[b];
			*cbloom_members = Min(*cbloom_members + nd->member_count, bloom_est_members(pop, *cbloom_len));
		}
		else
			*mode = SIFT_COAL_MEM_RANGE;
	}
	else if (*mode == SIFT_COAL_MEM_BLOOM && nmode == SIFT_COAL_MEM_EXACT)
	{
		uint32		nm = nd->bloom_len / (uint32) sizeof(int64);
		const char *em = blk + (nd->bloom_off - old_base);
		uint32		nb = *cbloom_len / 32;
		uint64		pop;

		for (uint32 j = 0; j < nm; j++)
		{
			int64		v;

			memcpy(&v, em + (Size) j * sizeof(v), sizeof(v));
			sift_bloom_add(*cbloom, nb, v);
		}
		pop = bloom_popcount(*cbloom, NULL, *cbloom_len);
		if (bloom_pop_fits(pop, *cbloom_len))
			*cbloom_members = Min(*cbloom_members + nm, bloom_est_members(pop, *cbloom_len));
		else
			*mode = SIFT_COAL_MEM_RANGE;
	}
}

static void
dayblocks_unpack_sec(const SiftScopeSection *sec, uint64 entries_off, uint32 cnt, uint32 key_ord, SiftScopeDayTable *dst)
{
	uint32		lo = 0,
				hi = cnt;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftScopeDayBlockEntry e;

		sift_scope_bytes_read(sec, entries_off + (uint64) mid * sizeof(e), sizeof(e), &e);
		if (e.key_ord < key_ord)
			lo = mid + 1;
		else
			hi = mid;
	}
	for (uint32 i = lo; i < cnt; i++)
	{
		SiftScopeDayBlockEntry e;
		char	   *owned;
		const char *bytes;

		sift_scope_bytes_read(sec, entries_off + (uint64) i * sizeof(e), sizeof(e), &e);
		if (e.key_ord != key_ord)
			break;
		SIFT_INVARIANT(sift_scope_bytes_fit(sec, e.off, e.len), "scope dayblock: entry outside section");
		bytes = sift_scope_bytes_view(sec, e.off, e.len, &owned);
		SIFT_INVARIANT(sift_dayblock_unpack_to_table(bytes, &e, dst), "scope dayblock: damaged dayblock");
		if (owned != NULL)
			pfree(owned);
	}
}

static bool
merge_cube_at(const SiftScopeMeta *m, const SiftScopeSection *s, uint64 off, uint32 len, SiftScopeCubeAcc *out)
{
	return sift_scube_read_ext(m, s, off, len, SIFT_SCOPE_NEED_ALL, out);
}

void
sift_scope_dayblocks_unpack_key(const SiftScopeMeta *m, uint32 key_ord, SiftScopeDayTable *dst)
{
	uint32		f[2];
	uint64		pool,
				off;

	if (m->dayblocks.len < 16)
		return;
	sift_scope_bytes_read(&m->dayblocks, m->dayblocks.len - 16, 8, f);
	sift_scope_bytes_read(&m->dayblocks, m->dayblocks.len - 8, 8, &pool);
	if (f[0] == 0 || (uint64) f[0] * sizeof(SiftScopeDayBlockEntry) + 16 > m->dayblocks.len || pool > m->dayblocks.len)
		return;
	off = m->dayblocks.len - 16 - (uint64) f[0] * sizeof(SiftScopeDayBlockEntry);
	if (off < pool)
		return;
	dayblocks_unpack_sec(&m->dayblocks, off, f[0], key_ord, dst);
}

static void
excl_ensure(SiftKeyExcl **dstp, SiftScopeShape shape)
{
	if (*dstp == NULL)
	{
		sift_phase_visit(sift_resource_id(scope_native_v3, excl_ensure_visits, count));
		*dstp = palloc0(sizeof(SiftKeyExcl));
		sift_scube_init(&(*dstp)->all, shape);
		sift_smonth_init(&(*dstp)->months);
		sift_sday_init(&(*dstp)->days);
	}
}

void
sift_scope_excl_merge_key(const SiftScopeMeta *m, uint32 key_ord, SiftScopeShape shape, SiftKeyExcl **dstp)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	SiftScopeCubeAcc c;
	uint32		lo = 0,
				hi;
	bool		found = false;

	if (m->excl.len < sizeof(ft))
		return;
	sift_phase_visit(sift_resource_id(scope_native_v3, excl_merge_key_visits, count));
	sift_scope_bytes_read(&m->excl, m->excl.len - sizeof(ft), sizeof(ft), &ft);
	if (ft.nkeys == 0 || ft.keys_off > m->excl.len || ft.months_off > m->excl.len || ft.dayblocks_off > m->excl.len)
		return;
	hi = ft.nkeys;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		sift_scope_bytes_read(&m->excl, ft.keys_off + (uint64) mid * sizeof(ek), sizeof(ek), &ek);
		if (ek.key_ord == key_ord)
		{
			found = true;
			break;
		}
		if (ek.key_ord < key_ord)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (!found)
		return;
	excl_ensure(dstp, shape);
	SIFT_INVARIANT(merge_cube_at(m, &m->excl, ek.all_off, ek.all_len, &c), "scope excl merge: damaged all cube");
	sift_scube_merge(&(*dstp)->all, &c, NULL);
	sift_scube_free(&c);
	for (uint32 i = 0; i < ek.nmonths; i++)
	{
		SiftScopeExclMonthCell mc;

		sift_scope_bytes_read(&m->excl, ft.months_off + (uint64) (ek.month_dir_off + i) * sizeof(mc), sizeof(mc), &mc);
		SIFT_INVARIANT(merge_cube_at(m, &m->excl, mc.cube_off, mc.cube_len, &c), "scope excl merge: damaged month cube");
		sift_smonth_merge_cube(&(*dstp)->months, shape, mc.month_id, &c, NULL);
		sift_scube_free(&c);
	}
	if (ft.ndayblocks > 0)
		dayblocks_unpack_sec(&m->excl, ft.dayblocks_off, ft.ndayblocks, key_ord, &(*dstp)->days);
}

static void
merge_excl_into(SiftKeyExcl **dst, const SiftKeyExcl *src, SiftScopeShape shape)
{
	excl_ensure(dst, shape);
	sift_scube_merge(&(*dst)->all, &src->all, NULL);
	sift_smonth_merge(&(*dst)->months, shape, &src->months, NULL);
	sift_sday_merge(&(*dst)->days, shape, &src->days, NULL);
}

void
sift_join_merge_l2_sources(const SiftScopeBuildSpec *spec, const SiftJoinSrc *src, uint32 nsrc,
						   SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
						   SiftScopeDayTable *days, SiftKeyExcl **excl)
{
	sift_phase_visit(sift_resource_id(scope_native_v3, join_merge_l2_visits, count));
	for (uint32 s = 0; s < nsrc; s++)
	{
		const SiftScopeMeta *m = src[s].meta;
		const SiftScopeL2Root *r = src[s].root;
		SiftScopeCubeAcc c;
		uint32		ord;

		if (r == NULL)
			continue;
		if (src[s].kept_cube != NULL)
		{
			sift_scube_merge(all, src[s].kept_cube, NULL);
			if (months != NULL && src[s].kept_months != NULL)
				sift_smonth_merge(months, spec->shape, src[s].kept_months, NULL);
			if (days != NULL && src[s].kept_days != NULL)
				sift_sday_merge(days, spec->shape, src[s].kept_days, NULL);
			if (excl != NULL && src[s].kept_excl != NULL)
				merge_excl_into(excl, src[s].kept_excl, spec->shape);
			continue;
		}
		if (src[s].dirty_node != NULL)
		{
			uint32		ndirty = 0;

			for (uint32 i = 0; i < r->l1_count; i++)
				ndirty += src[s].dirty_node[i] ? 1 : 0;
			if (ndirty > 0)
			{
				SIFT_INVARIANT(ndirty == r->l1_count,
							   "scope join L2 merge: partial dirty nodes (%u of %u) under L1_MEAS_ONLY",
							   ndirty, r->l1_count);
				continue;
			}
		}
		if ((r->flags & SIFT_L2_PART_LOCAL) != 0)
		{
			SiftScopeCubeAcc *ka = NULL;
			SiftScopeMonthTable *km = NULL;
			SiftScopeDayTable *kd = NULL;
			SiftKeyExcl *ke = NULL;

			ord = src[s].root_ord != UINT32_MAX ? src[s].root_ord : sift_scope_root_ordinal(m, r);
			SIFT_INVARIANT(ord != UINT32_MAX &&
						   sift_v3_load_cold(m, r, ord, NULL, 0, spec->shape, &ka, &km, &kd, &ke),
						   "scope join L2 merge: damaged native v3 partition cubes");
			if (ka != NULL)
			{
				sift_scube_merge(all, ka, NULL);
				sift_scube_free(ka);
				pfree(ka);
			}
			if (km != NULL)
			{
				sift_smonth_merge(months, spec->shape, km, NULL);
				sift_smonth_free(km);
				pfree(km);
			}
			if (kd != NULL)
			{
				if (days != NULL)
					sift_sday_merge(days, spec->shape, kd, NULL);
				sift_sday_free(kd);
				pfree(kd);
			}
			if (ke != NULL)
			{
				if ((spec->flags & SIFT_SMETA_DUAL_EXCL) != 0 && excl != NULL)
					merge_excl_into(excl, ke, spec->shape);
				sift_scube_free(&ke->all);
				sift_smonth_free(&ke->months);
				sift_sday_free(&ke->days);
				pfree(ke);
			}
			continue;
		}
		SIFT_INVARIANT(sift_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, &c),
					   "scope join L2 merge: damaged L2 all cube");
		sift_scube_merge(all, &c, NULL);
		sift_scube_free(&c);
		if (r->nmonths > 0)
		{
			const uint64 dir_off = sift_scope_l2_month_dir_off(r);
			const uint64 cbase = (r->flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 ? sift_scope_l2_base(r) : 0;

			for (uint32 j = 0; j < r->nmonths; j++)
			{
				SiftScopeMonthCell cell;

				sift_scope_bytes_read(&m->l2, dir_off + (uint64) j * sizeof(cell), sizeof(cell), &cell);
				SIFT_INVARIANT(sift_scope_bytes_fit(&m->l2, cbase + cell.cube_off, cell.cube_len),
							   "scope join L2 merge: L2 month cube outside section");
				SIFT_INVARIANT(sift_scube_read_ext(m, &m->l2, cbase + cell.cube_off, cell.cube_len, SIFT_SCOPE_NEED_ALL, &c),
							   "scope join L2 merge: damaged L2 month cube");
				sift_smonth_merge_cube(months, spec->shape, cell.month_id, &c, NULL);
				sift_scube_free(&c);
			}
		}
		ord = src[s].root_ord != UINT32_MAX ? src[s].root_ord : sift_scope_root_ordinal(m, r);
		if (days != NULL && m->dayblocks.len > 0 && ord != UINT32_MAX)
			sift_scope_dayblocks_unpack_key(m, ord, days);
		if ((spec->flags & SIFT_SMETA_DUAL_EXCL) && m->excl.len > 0 && ord != UINT32_MAX)
			sift_scope_excl_merge_key(m, ord, spec->shape, excl);
	}
}
