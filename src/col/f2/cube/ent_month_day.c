/*
 * col/f2/cube/ent_month_day.c - per-(entity, month) day-presence bitmasks for
 * rolling-day distinct entity counts in SEC_SCOPE_ENTITY_MONTH. Portable (core/host.h only).
 */
#include "core/host.h"

#include "col/f2/cube/ent_month_int.h"

uint8
sift_em_dm_encode(const SiftEmDayMasks *dm, uint32 nmeas, StringInfo out)
{
	SiftEmDayMaskHdr hdr = {0};
	const uint32 lim = Min(nmeas, SIFT_SCOPE_MEAS_CAP);
	const int	start = out->len;

	if (dm == NULL || !dm->valid || dm->day_mask == 0)
		return 0;
	hdr.day_mask = dm->day_mask;
	hdr.skip_mask = dm->skip_mask;
	for (uint32 m = 0; m < lim; m++)
	{
		const uint32 mm = dm->meas_day_mask[m] & dm->day_mask;

		if (mm == 0)
			continue;
		if (mm == dm->day_mask)
			hdr.full_meas_mask |= UINT32_C(1) << m;
		else
			hdr.part_meas_mask |= UINT32_C(1) << m;
	}
	appendBinaryStringInfo(out, (const char *) &hdr, sizeof(hdr));
	for (uint32 pm = hdr.part_meas_mask; pm != 0; pm &= pm - 1)
	{
		const uint32 m = (uint32) __builtin_ctz(pm);
		const uint32 v = dm->meas_day_mask[m] & dm->day_mask;

		appendBinaryStringInfo(out, (const char *) &v, sizeof(v));
	}
	return (uint8) (out->len - start);
}

bool
sift_em_dm_decode(const char *bytes, uint8 len, SiftEmDayMasks *out)
{
	SiftEmDayMaskHdr hdr;
	uint32		npart;
	const char *p;

	memset(out, 0, sizeof(*out));
	if (len < sizeof(hdr))
		return false;
	memcpy(&hdr, bytes, sizeof(hdr));
	npart = (uint32) sift_pc64(hdr.part_meas_mask);
	if ((uint32) len != sizeof(hdr) + npart * sizeof(uint32))
		return false;
	out->valid = true;
	out->day_mask = hdr.day_mask;
	out->skip_mask = hdr.skip_mask;
	p = bytes + sizeof(hdr);
	for (uint32 fm = hdr.full_meas_mask; fm != 0; fm &= fm - 1)
		out->meas_day_mask[__builtin_ctz(fm)] = hdr.day_mask;
	for (uint32 pm = hdr.part_meas_mask; pm != 0; pm &= pm - 1)
	{
		uint32		v;

		memcpy(&v, p, sizeof(v));
		p += sizeof(v);
		out->meas_day_mask[__builtin_ctz(pm)] = v;
	}
	return true;
}

void
sift_em_dm_merge(SiftEmDayMasks *dst, const SiftEmDayMasks *src)
{
	if (!dst->valid || src == NULL || !src->valid)
	{
		dst->valid = false;
		return;
	}
	dst->day_mask |= src->day_mask;
	dst->skip_mask |= src->skip_mask;
	for (uint32 m = 0; m < SIFT_SCOPE_MEAS_CAP; m++)
		dst->meas_day_mask[m] |= src->meas_day_mask[m];
}

void
sift_em_dm_add_row(EmSlotHdr *h, uint32 *dm, const SiftScopeShape *sh, const bool *valid, int64 ts)
{
	int32		d;
	uint32		dbit;

	if (h->k.month_id == SIFT_SCOPE_NO_MONTH || !sift_day_time_ok(ts))
	{
		h->day_unknown = 1;
		return;
	}
	d = sift_scope_day_of(ts) - sift_scope_day_of(sift_scope_month_start(h->k.month_id));
	if (d < 0 || d >= 31)
	{
		h->day_unknown = 1;
		return;
	}
	dbit = UINT32_C(1) << d;
	h->day_mask |= dbit;
	for (uint32 m = 0; m < sh->nmeas; m++)
		if (valid[m])
			dm[m] |= dbit;
}

void
sift_em_dm_add_cube(EmSlotHdr *h, uint32 *dm, const SiftScopeShape *sh, const SiftScopeCubeAcc *src)
{
	int32		d0,
				d1,
				d;
	uint32		dbit;

	if (h->k.month_id == SIFT_SCOPE_NO_MONTH || !src->has_time ||
		!sift_day_time_ok(src->time_min) || !sift_day_time_ok(src->time_max))
	{
		h->day_unknown = 1;
		return;
	}
	d0 = sift_scope_day_of(src->time_min);
	d1 = sift_scope_day_of(src->time_max);
	if (d0 != d1)
	{
		h->day_unknown = 1;
		return;
	}
	d = d0 - sift_scope_day_of(sift_scope_month_start(h->k.month_id));
	if (d < 0 || d >= 31)
	{
		h->day_unknown = 1;
		return;
	}
	dbit = UINT32_C(1) << d;
	h->day_mask |= dbit;
	for (uint32 m = 0; m < sh->nmeas; m++)
		if (src->row_count > src->leaf[m].nnull)
			dm[m] |= dbit;
}

void
sift_em_dm_merge_slot(EmSlotHdr *dh, uint32 *ddm, const EmSlotHdr *sh, const uint32 *sdm, uint32 nmeas)
{
	dh->day_mask |= sh->day_mask;
	dh->day_unknown |= sh->day_unknown;
	for (uint32 m = 0; m < nmeas; m++)
		ddm[m] |= sdm[m];
}

void
sift_em_dm_from_slot(const EmSlotHdr *h, const uint32 *dm, uint32 nmeas, SiftEmDayMasks *out)
{
	memset(out, 0, sizeof(*out));
	if (h->day_unknown || h->day_mask == 0 || h->k.month_id == SIFT_SCOPE_NO_MONTH)
		return;
	out->valid = true;
	out->day_mask = h->day_mask;
	out->skip_mask = h->skip_mask;
	if (nmeas > 0)
		memcpy(out->meas_day_mask, dm, (Size) Min(nmeas, SIFT_SCOPE_MEAS_CAP) * sizeof(uint32));
}

bool
sift_scope_entity_month_day_presence(const SiftScopeMeta *m, int64 entity_id, int32 day_lo, int32 day_hi,
									 bool include_live, bool include_excl, uint32 meas_mask,
									 const uint32 *grp_masks, int ngrps,
									 bool *any_row_out, uint32 *present_mask_out,
									 uint32 *skip_mask_out, bool *unknown_out)
{
	SiftScopeEntityMonthHeader hdr;
	const int32 mo_lo = sift_scope_month_of(sift_scope_day_start(day_lo));
	const int32 mo_hi = sift_scope_month_of(sift_scope_day_start(day_hi));
	uint32		at,
				present = 0,
				skip = 0;
	bool		any_row = false;

	*any_row_out = false;
	*present_mask_out = 0;
	*skip_mask_out = 0;
	*unknown_out = false;
	if (!sift_em_open_sec_hdr(&m->entity_month, &hdr))
		return false;
	at = sift_em_find_entity(&m->entity_month, &hdr, entity_id);
	for (; at < hdr.nentries; at++)
	{
		SiftScopeEntityMonthEntry e;
		int32		mo_d0,
					mo_d1,
					w0,
					w1;
		uint32		want_bits;

		sift_scope_bytes_read(&m->entity_month, hdr.entries_off + (uint64) at * sizeof(e), sizeof(e), &e);
		if (e.entity_id != entity_id)
			break;
		if ((e.is_excl == 0 && !include_live) || (e.is_excl != 0 && !include_excl))
			continue;
		if (e.month_id < mo_lo || e.month_id > mo_hi)
			continue;
		mo_d0 = sift_scope_day_of(sift_scope_month_start(e.month_id));
		mo_d1 = sift_scope_day_of(sift_scope_month_end(e.month_id) - 1);
		w0 = Max(day_lo, mo_d0);
		w1 = Min(day_hi, mo_d1);
		if (w0 > w1)
			continue;
		want_bits = (UINT32_C(2) << (w1 - mo_d0)) - (UINT32_C(1) << (w0 - mo_d0));
		if (e.day_mask_len > 0)
		{
			char		dmbuf[160];
			SiftEmDayMasks dm;

			if (e.day_mask_len > sizeof(dmbuf) ||
				!sift_scope_bytes_fit(&m->entity_month, hdr.cubes_off + e.cube_off + e.cube_len, e.day_mask_len))
			{
				*unknown_out = true;
				return false;
			}
			sift_scope_bytes_read(&m->entity_month, hdr.cubes_off + e.cube_off + e.cube_len, e.day_mask_len, dmbuf);
			if (!sift_em_dm_decode(dmbuf, e.day_mask_len, &dm))
			{
				*unknown_out = true;
				return false;
			}
			if ((dm.day_mask & want_bits) != 0)
			{
				any_row = true;
				skip |= dm.skip_mask & meas_mask;
				for (uint32 rem = meas_mask & ~present; rem != 0; rem &= rem - 1)
				{
					const uint32 att = (uint32) __builtin_ctz(rem);

					if ((dm.meas_day_mask[att] & want_bits) != 0)
						present |= UINT32_C(1) << att;
				}
			}
		}
		else if (w0 == mo_d0 && w1 == mo_d1)
		{
			char		cbuf[4096];
			char	   *owned = NULL;
			const char *bytes;
			uint64		row_count = 0;
			uint64		nnull[SIFT_SCOPE_MEAS_CAP];
			uint16		zflags[SIFT_SCOPE_MEAS_CAP];
			uint16		nmeas = 0;

			if (!sift_scope_bytes_fit(&m->entity_month, hdr.cubes_off + e.cube_off, e.cube_len))
				continue;
			if (m->entity_month.p != NULL)
				bytes = m->entity_month.p + hdr.cubes_off + e.cube_off;
			else if (e.cube_len <= sizeof(cbuf))
			{
				sift_scope_bytes_read(&m->entity_month, hdr.cubes_off + e.cube_off, e.cube_len, cbuf);
				bytes = cbuf;
			}
			else
				bytes = sift_scope_bytes_view(&m->entity_month, hdr.cubes_off + e.cube_off, e.cube_len, &owned);
			if (sift_scube_read_leaf_nn(bytes, e.cube_len, meas_mask, &row_count, nnull, zflags, &nmeas) && row_count > 0)
			{
				uint32		mm = meas_mask;

				any_row = true;
				for (uint32 att = 0; att < nmeas && mm != 0; att++)
				{
					const uint32 bit = UINT32_C(1) << att;

					if (!(mm & bit))
						continue;
					mm &= ~bit;
					if (zflags[att] & SIFT_SLA_SKIP)
						skip |= bit;
					else if (row_count > nnull[att])
						present |= bit;
				}
				if (mm != 0)
					skip |= mm;
			}
			if (owned != NULL)
				pfree(owned);
		}
		else
		{
			*unknown_out = true;
			return false;
		}
		if (skip & meas_mask)
			break;
		if (any_row)
		{
			if (meas_mask == 0)
				break;
			if (ngrps > 0 && grp_masks != NULL)
			{
				bool		all_hit = true;

				for (int g = 0; g < ngrps; g++)
					if ((present & grp_masks[g]) == 0)
					{
						all_hit = false;
						break;
					}
				if (all_hit)
					break;
			}
			else if ((present & meas_mask) == meas_mask)
				break;
		}
	}
	*any_row_out = any_row;
	*present_mask_out = present;
	*skip_mask_out = skip;
	return any_row;
}
