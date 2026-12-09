/*
 * col/f2/cube/join_coal.c - level-1 node encoding and member-filter coalescing helpers
 * shared with join.c (same-origin + cross-origin exact, Bloom bitwise-OR, and fragmented
 * range fallback). Private to col/f2/cube/.
 */
/* check-memory: allow-allocs member/bloom scratch buffers are bounded to one L1 node (<= 64 granule refs) */
#include "core/host.h"

#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/int.h"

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

void
sift_l1_encode_full(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs,
					const int64 *members, uint32 nmembers, const char *raw_bloom, uint32 raw_bloom_len,
					const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days,
					const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
					const SiftScopeDayTable *excl_days)
{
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
	sift_scube_write(blk, all);
	d->all_cube_len = blk->len - d->all_cube_off;
	if (months->n > UINT16_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope level-1 month count %u exceeds %u limit", months->n, UINT16_MAX),
						errhint("Narrow the timestamp range per scope key.")));
	d->nmonths = (uint16) months->n;
	if (d->nmonths > 0)
	{
		SiftScopeMonthCell *cells = palloc(sizeof(*cells) * d->nmonths);

		d->flags |= SIFT_L1_HAS_MONTHS;
		for (uint32 i = 0; i < d->nmonths; i++)
		{
			uint32		at = blk->len;

			sift_scube_write(blk, &months->e[i].cube);
			cells[i] = (SiftScopeMonthCell) {months->e[i].month_id, at, blk->len - at};
		}
		d->month_dir_off = blk->len;
		appendBinaryStringInfo(blk, (char *) cells, d->nmonths * sizeof(*cells));
		pfree(cells);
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

/* Metadata check for coalescing two adjacent nodes (same-origin OR cross-origin, exact / Bloom OR / fragmented range fallback) */
bool
sift_join_coalescible_state(SiftCoalMemMode amode, uint32 arefs, uint32 abloom_len, uint64 amembers, const SiftScopeL1Node *b)
{
	const SiftCoalMemMode bmode = node_mem_mode(b);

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
	return sift_join_coalescible_state(node_mem_mode(a), a->nrefs, a->bloom_len,
									   node_mem_mode(a) == SIFT_COAL_MEM_EXACT ? a->bloom_len / sizeof(int64) : a->member_count, b);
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

		if (sift_join_coalescible_pair(&prev, &cur))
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
			*cbloom_len = nd->bloom_len;
			*cbloom = palloc(nd->bloom_len);
			memcpy(*cbloom, blk + (nd->bloom_off - old_base), nd->bloom_len);
			*cbloom_members = nd->member_count;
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
		if (bloom_fits_density((uint64) *ncmembers + nd->member_count, nd->bloom_len))
		{
			uint32		nb = nd->bloom_len / 32;

			*cbloom_len = nd->bloom_len;
			*cbloom = palloc(nd->bloom_len);
			memcpy(*cbloom, blk + (nd->bloom_off - old_base), nd->bloom_len);
			for (uint32 j = 0; j < *ncmembers; j++)
				sift_bloom_add(*cbloom, nb, (*cmembers)[j]);
			*cbloom_members = (uint64) *ncmembers + nd->member_count;
			*mode = SIFT_COAL_MEM_BLOOM;
		}
		else
			*mode = SIFT_COAL_MEM_RANGE;
	}
	else if (*mode == SIFT_COAL_MEM_BLOOM && nmode == SIFT_COAL_MEM_BLOOM)
	{
		if (nd->bloom_len == *cbloom_len && bloom_fits_density(*cbloom_members + nd->member_count, *cbloom_len))
		{
			const char *sb = blk + (nd->bloom_off - old_base);

			for (uint32 b = 0; b < *cbloom_len; b++)
				(*cbloom)[b] |= sb[b];
			*cbloom_members += nd->member_count;
		}
		else
			*mode = SIFT_COAL_MEM_RANGE;
	}
	else if (*mode == SIFT_COAL_MEM_BLOOM && nmode == SIFT_COAL_MEM_EXACT)
	{
		uint32		nm = nd->bloom_len / (uint32) sizeof(int64);

		if (bloom_fits_density(*cbloom_members + nm, *cbloom_len))
		{
			const char *em = blk + (nd->bloom_off - old_base);
			uint32		nb = *cbloom_len / 32;

			for (uint32 j = 0; j < nm; j++)
			{
				int64		v;

				memcpy(&v, em + (Size) j * sizeof(v), sizeof(v));
				sift_bloom_add(*cbloom, nb, v);
			}
			*cbloom_members += nm;
		}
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
merge_cube_at(const SiftScopeSection *s, uint64 off, uint32 len, SiftScopeCubeAcc *out)
{
	char	   *owned;
	bool		ok;

	if (!sift_scope_bytes_fit(s, off, len))
		return false;
	ok = sift_scube_read(sift_scope_bytes_view(s, off, len, &owned), len, out);
	if (owned != NULL)
		pfree(owned);
	return ok;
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
	if (*dstp == NULL)
	{
		*dstp = palloc0(sizeof(SiftKeyExcl));
		sift_scube_init(&(*dstp)->all, shape);
		sift_smonth_init(&(*dstp)->months);
		sift_sday_init(&(*dstp)->days);
	}
	SIFT_INVARIANT(merge_cube_at(&m->excl, ek.all_off, ek.all_len, &c), "scope excl merge: damaged all cube");
	sift_scube_merge(&(*dstp)->all, &c, NULL);
	sift_scube_free(&c);
	for (uint32 i = 0; i < ek.nmonths; i++)
	{
		SiftScopeExclMonthCell mc;

		sift_scope_bytes_read(&m->excl, ft.months_off + (uint64) (ek.month_dir_off + i) * sizeof(mc), sizeof(mc), &mc);
		SIFT_INVARIANT(merge_cube_at(&m->excl, mc.cube_off, mc.cube_len, &c), "scope excl merge: damaged month cube");
		sift_smonth_merge_cube(&(*dstp)->months, shape, mc.month_id, &c, NULL);
		sift_scube_free(&c);
	}
	if (ft.ndayblocks > 0)
		dayblocks_unpack_sec(&m->excl, ft.dayblocks_off, ft.ndayblocks, key_ord, &(*dstp)->days);
}

void
sift_join_merge_l2_sources(const SiftScopeBuildSpec *spec, const SiftJoinSrc *src, uint32 nsrc,
						   SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
						   SiftScopeDayTable *days, SiftKeyExcl **excl)
{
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
			{
				if (*excl == NULL)
				{
					*excl = palloc0(sizeof(SiftKeyExcl));
					sift_scube_init(&(*excl)->all, spec->shape);
					sift_smonth_init(&(*excl)->months);
					sift_sday_init(&(*excl)->days);
				}
				sift_scube_merge(&(*excl)->all, &src[s].kept_excl->all, NULL);
				sift_smonth_merge(&(*excl)->months, spec->shape, &src[s].kept_excl->months, NULL);
				sift_sday_merge(&(*excl)->days, spec->shape, &src[s].kept_excl->days, NULL);
			}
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
				char	   *owned;
				const char *bytes;

				sift_scope_bytes_read(&m->l2, dir_off + (uint64) j * sizeof(cell), sizeof(cell), &cell);
				SIFT_INVARIANT(sift_scope_bytes_fit(&m->l2, cbase + cell.cube_off, cell.cube_len),
							   "scope join L2 merge: L2 month cube outside section");
				bytes = sift_scope_bytes_view(&m->l2, cbase + cell.cube_off, cell.cube_len, &owned);
				SIFT_INVARIANT(sift_scube_read(bytes, cell.cube_len, &c),
							   "scope join L2 merge: damaged L2 month cube");
				if (owned != NULL)
					pfree(owned);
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
