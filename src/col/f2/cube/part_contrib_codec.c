/*
 * col/f2/cube/part_contrib_codec.c - per-(key, partition) contribution blob
 * encoding, folding, directory lookup, and cold-partition loading.
 */
/* check-memory: allow-allocs kept cube accumulators follow cold partitions of one key */
#include "core/host.h"

#include "core/bounds.h"
#include "col/f2/cube/build_int.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/part_contrib.h"

static void
pcontrib_ensure_excl(SiftKeyExcl **ex, SiftScopeShape shape)
{
	if (*ex != NULL) return;
	*ex = palloc0(sizeof(SiftKeyExcl));
	sift_scube_init(&(*ex)->all, shape);
	sift_smonth_init(&(*ex)->months);
	sift_sday_init(&(*ex)->days);
}

void
sift_pcontrib_free_excl(SiftKeyExcl **ex)
{
	if (*ex == NULL) return;
	sift_scube_free(&(*ex)->all); sift_smonth_free(&(*ex)->months); sift_sday_free(&(*ex)->days);
	pfree(*ex); *ex = NULL;
}

uint64
sift_pcontrib_single_part_id(const SiftScopeMeta *m, const SiftScopeL2Root *r)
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

void
sift_pcontrib_encode_state(SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
						   SiftKeyExcl **excl, StringInfo out)
{
	sift_smonth_sort(months);
	sift_pcontrib_encode(all, months, NULL,
						 *excl != NULL ? &(*excl)->all : NULL,
						 *excl != NULL ? &(*excl)->months : NULL,
						 NULL, out);
	sift_scube_free(all);
	sift_smonth_free(months);
	sift_pcontrib_free_excl(excl);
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
	sift_pcontrib_encode_state(&all, &months, &excl, out);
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
		if ((r->flags & SIFT_L2_PART_LOCAL) != 0 && sift_shape_needs_pcontrib(shape))
			return false;
		if (!sift_shape_needs_pcontrib(shape))
		{
			if (!sift_pcontrib_fold_cold_l1(old, r, dirty_parts, ndirty_parts, shape, true, has_time, dual,
											kept_all, kept_months, kept_days, kept_excl))
				return false;
		}
		else
		{
			const uint64 pid = sift_pcontrib_single_part_id(old, r);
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
