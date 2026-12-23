/*
 * col/f2/cube/ent_month_day.c - per-(entity, month) day-presence bitmasks for
 * rolling-day distinct entity counts in SEC_SCOPE_ENTITY_MONTH. Portable (core/host.h only).
 */
#include "core/host.h"

#include "col/f2/cube/ent_month_int.h"

uint8
sift_em_dm_encode(const SiftEmDayMasks *dm, uint32 nmeas, StringInfo out)
{
	const uint32 lim = Min(nmeas, SIFT_SCOPE_MEAS_CAP);
	const int	start = out->len;
	SiftMeasMask full = SIFT_MM_ZERO;
	SiftMeasMask part = SIFT_MM_ZERO;
	SiftMeasMask skip;

	if (dm == NULL || !dm->valid || dm->day_mask == 0)
		return 0;
	skip = dm->skip_mask;
	for (uint32 m = 0; m < lim; m++)
	{
		const uint32 mm = dm->meas_day_mask[m] & dm->day_mask;

		if (mm == 0)
			continue;
		if (mm == dm->day_mask)
			sift_mm_set(&full, m);
		else
			sift_mm_set(&part, m);
	}
	if (!sift_mm_has_high32(full) && !sift_mm_has_high32(part) && !sift_mm_has_high32(skip))
	{
		SiftEmDayMaskHdr hdr = {
			.day_mask = dm->day_mask,
			.full_meas_mask = sift_mm_low32(full),
			.part_meas_mask = sift_mm_low32(part),
			.skip_mask = sift_mm_low32(skip),
		};

		appendBinaryStringInfo(out, (const char *) &hdr, sizeof(hdr));
		for (uint32 pm = hdr.part_meas_mask; pm != 0; pm &= pm - 1)
		{
			const uint32 m = (uint32) __builtin_ctz(pm);
			const uint32 v = dm->meas_day_mask[m] & dm->day_mask;

			appendBinaryStringInfo(out, (const char *) &v, sizeof(v));
		}
		return (uint8) (out->len - start);
	}
	{
		const uint16 nwords = SIFT_SCOPE_MEAS_WORDS;
		const uint16 total_len = (uint16) (sizeof(uint16) + sizeof(uint32) + sizeof(uint16) +
										   3U * sizeof(full.w) +
										   (uint32) sift_mm_popcount(part) * sizeof(uint32));
		SiftMeasMask pm = part;
		int			m;

		appendBinaryStringInfo(out, (const char *) &total_len, sizeof(total_len));
		appendBinaryStringInfo(out, (const char *) &dm->day_mask, sizeof(dm->day_mask));
		appendBinaryStringInfo(out, (const char *) &nwords, sizeof(nwords));
		appendBinaryStringInfo(out, (const char *) full.w, sizeof(full.w));
		appendBinaryStringInfo(out, (const char *) part.w, sizeof(part.w));
		appendBinaryStringInfo(out, (const char *) skip.w, sizeof(skip.w));
		while ((m = sift_mm_next(&pm)) >= 0)
		{
			const uint32 v = dm->meas_day_mask[m] & dm->day_mask;

			appendBinaryStringInfo(out, (const char *) &v, sizeof(v));
		}
		return SIFT_EM_DM_WIDE_LEN;
	}
}

bool
sift_em_dm_wire_len(const SiftScopeSection *sec, uint64 off, uint8 entry_dmlen, uint32 *len_out)
{
	if (entry_dmlen < SIFT_EM_DM_WIDE_LEN)
	{
		*len_out = entry_dmlen;
		return entry_dmlen == 0 || sift_scope_bytes_fit(sec, off, entry_dmlen);
	}
	{
		uint16		wlen = 0;

		if (!sift_scope_bytes_fit(sec, off, sizeof(wlen)))
			return false;
		sift_scope_bytes_read(sec, off, sizeof(wlen), &wlen);
		if (wlen < sizeof(wlen) + sizeof(uint32) + sizeof(uint16) ||
			wlen > SIFT_EM_DM_WIRE_BYTES ||
			!sift_scope_bytes_fit(sec, off, wlen))
			return false;
		*len_out = wlen;
		return true;
	}
}

bool
sift_em_dm_decode(const char *bytes, uint32 len, bool wide, SiftEmDayMasks *out)
{
	memset(out, 0, sizeof(*out));
	if (!wide)
	{
		SiftEmDayMaskHdr hdr;
		uint32		npart;
		const char *p;

		if (len < sizeof(hdr))
			return false;
		memcpy(&hdr, bytes, sizeof(hdr));
		npart = (uint32) sift_pc64(hdr.part_meas_mask);
		if (len != sizeof(hdr) + npart * sizeof(uint32))
			return false;
		out->valid = true;
		out->day_mask = hdr.day_mask;
		out->skip_mask = sift_mm_from_u32(hdr.skip_mask);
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
	{
		uint16		total_len = 0, nwords = 0;
		uint32		day_mask = 0;
		SiftMeasMask full = SIFT_MM_ZERO, part = SIFT_MM_ZERO, skip = SIFT_MM_ZERO;
		const char *p = bytes;
		uint32		hdr_sz;
		int			m;

		if (len < sizeof(total_len) + sizeof(day_mask) + sizeof(nwords))
			return false;
		memcpy(&total_len, p, sizeof(total_len));
		p += sizeof(total_len);
		memcpy(&day_mask, p, sizeof(day_mask));
		p += sizeof(day_mask);
		memcpy(&nwords, p, sizeof(nwords));
		p += sizeof(nwords);
		if (total_len != len || nwords == 0 || nwords > SIFT_SCOPE_MEAS_WORDS)
			return false;
		hdr_sz = (uint32) (sizeof(total_len) + sizeof(day_mask) + sizeof(nwords) +
						   3U * (uint32) nwords * sizeof(uint64));
		if (len < hdr_sz)
			return false;
		memcpy(full.w, p, (Size) nwords * sizeof(uint64));
		p += (Size) nwords * sizeof(uint64);
		memcpy(part.w, p, (Size) nwords * sizeof(uint64));
		p += (Size) nwords * sizeof(uint64);
		memcpy(skip.w, p, (Size) nwords * sizeof(uint64));
		p += (Size) nwords * sizeof(uint64);
		if (len != hdr_sz + (uint32) sift_mm_popcount(part) * sizeof(uint32))
			return false;
		out->valid = true;
		out->day_mask = day_mask;
		out->skip_mask = skip;
		while ((m = sift_mm_next(&full)) >= 0)
			out->meas_day_mask[m] = day_mask;
		while ((m = sift_mm_next(&part)) >= 0)
		{
			uint32		v;

			memcpy(&v, p, sizeof(v));
			p += sizeof(v);
			out->meas_day_mask[m] = v;
		}
		return true;
	}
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
	dst->skip_mask = sift_mm_or(dst->skip_mask, src->skip_mask);
	for (uint32 m = 0; m < SIFT_SCOPE_MEAS_CAP; m++)
		dst->meas_day_mask[m] |= src->meas_day_mask[m];
}

static bool
em_dm_day_bit(EmSlotHdr *h, int32 day, uint32 *bit_out)
{
	const int32 d = day - sift_scope_day_of(sift_scope_month_start(h->k.month_id));

	if (d < 0 || d >= 31)
	{
		h->day_unknown = 1;
		return false;
	}
	*bit_out = UINT32_C(1) << d;
	h->day_mask |= *bit_out;
	return true;
}

void
sift_em_dm_add_row(EmSlotHdr *h, uint32 *dm, const SiftScopeShape *sh, const bool *valid, int64 ts)
{
	uint32		dbit;

	if (h->k.month_id == SIFT_SCOPE_NO_MONTH || !sift_day_time_ok(ts))
	{
		h->day_unknown = 1;
		return;
	}
	if (!em_dm_day_bit(h, sift_scope_day_of(ts), &dbit))
		return;
	for (uint32 m = 0; m < sh->nmeas; m++)
		if (valid[m])
			dm[m] |= dbit;
}

void
sift_em_dm_add_cube(EmSlotHdr *h, uint32 *dm, const SiftScopeShape *sh, const SiftScopeCubeAcc *src)
{
	int32		d0,
				d1;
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
	if (!em_dm_day_bit(h, d0, &dbit))
		return;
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
									 bool include_live, bool include_excl, SiftMeasMask meas_mask,
									 const SiftMeasMask *grp_masks, int ngrps,
									 bool *any_row_out, SiftMeasMask *present_mask_out,
									 SiftMeasMask *skip_mask_out, bool *unknown_out)
{
	SiftScopeEntityMonthHeader hdr;
	const int32 mo_lo = sift_scope_month_of(sift_scope_day_start(day_lo));
	const int32 mo_hi = sift_scope_month_of(sift_scope_day_start(day_hi));
	uint32		at;
	SiftMeasMask present = SIFT_MM_ZERO;
	SiftMeasMask skip = SIFT_MM_ZERO;
	bool		any_row = false;

	*any_row_out = false;
	*present_mask_out = SIFT_MM_ZERO;
	*skip_mask_out = SIFT_MM_ZERO;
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
			char		dmbuf[SIFT_EM_DM_WIRE_BYTES];
			SiftEmDayMasks dm;
			uint32		dm_bytes = 0;

			if (!sift_em_dm_wire_len(&m->entity_month, hdr.cubes_off + e.cube_off + e.cube_len,
									 e.day_mask_len, &dm_bytes) ||
				dm_bytes > sizeof(dmbuf))
			{
				*unknown_out = true;
				return false;
			}
			sift_scope_bytes_read(&m->entity_month, hdr.cubes_off + e.cube_off + e.cube_len, dm_bytes, dmbuf);
			if (!sift_em_dm_decode(dmbuf, dm_bytes, e.day_mask_len == SIFT_EM_DM_WIDE_LEN, &dm))
			{
				*unknown_out = true;
				return false;
			}
			if ((dm.day_mask & want_bits) != 0)
			{
				SiftMeasMask rem = sift_mm_andnot(meas_mask, present);
				int			att;

				any_row = true;
				skip = sift_mm_or(skip, sift_mm_and(dm.skip_mask, meas_mask));
				while ((att = sift_mm_next(&rem)) >= 0)
					if ((dm.meas_day_mask[att] & want_bits) != 0)
						sift_mm_set(&present, (uint32) att);
			}
		}
		else if (w0 == mo_d0 && w1 == mo_d1)
			sift_em_read_cube_presence(m, &hdr, &e, meas_mask, true, &any_row, &present, &skip);
		else
		{
			*unknown_out = true;
			return false;
		}
		if (sift_mm_any(sift_mm_and(skip, meas_mask)))
			break;
		if (any_row && (!sift_mm_any(meas_mask) || sift_em_presence_done(present, meas_mask, grp_masks, ngrps)))
			break;
	}
	*any_row_out = any_row;
	*present_mask_out = present;
	*skip_mask_out = skip;
	return any_row;
}
