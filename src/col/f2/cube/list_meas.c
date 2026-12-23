#include "postgres.h"

#include <math.h>

#include "mb/pg_wchar.h"

#include "col/f2/cube/meta.h"

typedef struct ListMeasureWire
{
	uint16		parent_leaf;
	uint16		val_leaf;
	uint16		avg_slot;
	uint16		cnt_slot;
	uint8		flags;
	uint8		nenums;
	uint16		pad;
	uint32		enum_complete_mask;
	double		bin_cut[2];
} ListMeasureWire;

StaticAssertDecl(sizeof(ListMeasureWire) == 32, "scope list measure wire size");

typedef struct ListEnumWire
{
	uint16		leaf;
	uint16		slot;
	uint16		val_len;
	uint16		pad;
} ListEnumWire;

StaticAssertDecl(sizeof(ListEnumWire) == 8, "scope list enum wire size");

void
sift_scope_list_meas_write(StringInfo out, const SiftScopeListMeasures *lists)
{
	const uint16 hdr[2] = {lists->n, 0};

	appendBinaryStringInfo(out, (const char *) hdr, sizeof(hdr));
	for (int i = 0; i < lists->n; i++)
	{
		const SiftScopeListMeasure *m = &lists->entry[i];
		const ListMeasureWire w = {
			.parent_leaf = m->parent_leaf,
			.val_leaf = m->val_leaf,
			.avg_slot = m->avg_slot,
			.cnt_slot = m->cnt_slot,
			.flags = m->has_bins ? SIFT_LIST_MEAS_BINS : 0U,
			.nenums = m->nenums,
			.enum_complete_mask = m->enum_complete_mask,
			.bin_cut = {m->bin_cut[0], m->bin_cut[1]}
		};

		appendBinaryStringInfo(out, (const char *) &w, sizeof(w));
		for (int e = 0; e < m->nenums; e++)
		{
			const SiftScopeListEnum *en = &m->enums[e];
			const ListEnumWire ew = {
				.leaf = en->leaf,
				.slot = en->slot,
				.val_len = (uint16) strlen(en->val)
			};

			appendBinaryStringInfo(out, (const char *) &ew, sizeof(ew));
		}
	}
	for (int i = 0; i < lists->n; i++)
	{
		const SiftScopeListMeasure *m = &lists->entry[i];

		for (int e = 0; e < m->nenums; e++)
		{
			const uint32 len = (uint32) strlen(m->enums[e].val);

			if (len > 0)
				appendBinaryStringInfo(out, m->enums[e].val, (int) len);
		}
	}
}

bool
sift_scope_list_meas_read(SiftScopeMeta *meta, const SiftScopeSection *sec)
{
	SiftScopeListMeasures *lists = &meta->list_meas;
	SiftScopeMapMeasures *maps = &meta->map_meas;
	uint16		hdr[2];
	uint64		off = sizeof(hdr);
	uint64		str_off;
	uint16		expect_slot = 0;

	memset(lists, 0, sizeof(*lists));
	if (sec->len < sizeof(hdr))
		return false;
	sift_scope_bytes_read(sec, 0, sizeof(hdr), hdr);
	if (hdr[0] == 0 || hdr[0] > SIFT_SCOPE_LIST_MAX || hdr[1] != 0)
		return false;
	for (int i = 0; i < hdr[0]; i++)
	{
		ListMeasureWire w;
		SiftScopeListMeasure *m = &lists->entry[i];

		if (off + sizeof(w) > sec->len)
			return false;
		sift_scope_bytes_read(sec, off, sizeof(w), &w);
		off += sizeof(w);
		if (w.val_leaf == w.parent_leaf || w.avg_slot >= SIFT_SCOPE_MEAS_CAP ||
			w.cnt_slot != w.avg_slot + 1 || w.cnt_slot >= SIFT_SCOPE_MEAS_CAP ||
			w.nenums > SIFT_SCOPE_LIST_ENUM_MAX || w.cnt_slot + w.nenums >= SIFT_SCOPE_MEAS_CAP ||
			(i == 0 ? false : w.avg_slot != expect_slot) ||
			w.pad != 0 || (w.flags & ~SIFT_LIST_MEAS_BINS) != 0 ||
			((w.flags & SIFT_LIST_MEAS_BINS) && (!isfinite(w.bin_cut[0]) || !isfinite(w.bin_cut[1]) || !(w.bin_cut[0] < w.bin_cut[1]))))
			return false;
		if (off + (uint64) w.nenums * sizeof(ListEnumWire) > sec->len)
			return false;
		*m = (SiftScopeListMeasure) {
			.parent_leaf = w.parent_leaf,
			.val_leaf = w.val_leaf,
			.avg_slot = w.avg_slot,
			.cnt_slot = w.cnt_slot,
			.has_bins = (uint8) ((w.flags & SIFT_LIST_MEAS_BINS) != 0),
			.nenums = w.nenums,
			.enum_complete_mask = w.enum_complete_mask,
			.bin_cut = {w.bin_cut[0], w.bin_cut[1]}
		};
		for (int e = 0; e < w.nenums; e++)
		{
			ListEnumWire ew;

			sift_scope_bytes_read(sec, off, sizeof(ew), &ew);
			off += sizeof(ew);
			if (ew.pad != 0 || ew.leaf == w.parent_leaf || ew.leaf == w.val_leaf ||
				ew.slot != w.cnt_slot + 1 + e || ew.slot >= SIFT_SCOPE_MEAS_CAP ||
				ew.val_len >= SIFT_SCOPE_LIST_VAL_BYTES)
				return false;
			m->enums[e].leaf = ew.leaf;
			m->enums[e].slot = ew.slot;
			/* Stash val_len temporarily in val[0..1] via memcpy? Or decode in second pass cleanly. */
			memcpy(m->enums[e].val, &ew.val_len, sizeof(ew.val_len));
		}
		expect_slot = (uint16) (w.cnt_slot + 1 + w.nenums);
	}
	str_off = off;
	for (int i = 0; i < hdr[0]; i++)
	{
		SiftScopeListMeasure *m = &lists->entry[i];

		for (int e = 0; e < m->nenums; e++)
		{
			uint16		val_len;

			memcpy(&val_len, m->enums[e].val, sizeof(val_len));
			memset(m->enums[e].val, 0, sizeof(m->enums[e].val));
			if (val_len > sec->len - str_off)
				return false;
			if (val_len > 0)
			{
				sift_scope_bytes_read(sec, str_off, val_len, m->enums[e].val);
				if (memchr(m->enums[e].val, 0, val_len) != NULL ||
					pg_encoding_verifymbstr(PG_UTF8, m->enums[e].val, val_len) != val_len)
					return false;
				str_off += val_len;
			}
		}
	}
	if (str_off != sec->len || sift_mm_any(sift_mm_andnot(meta->base_bins.bin_meas, sift_mm_low_bits(lists->entry[0].avg_slot))) ||
		(maps->n > 0 && lists->entry[0].avg_slot < maps->entry[0].slot + maps->n))
		return false;
	lists->n = hdr[0];
	for (int i = 0; i < lists->n; i++)
	{
		const SiftScopeListMeasure *m = &lists->entry[i];

		if (m->has_bins)
			memcpy(maps->slot_cut[m->avg_slot], m->bin_cut, sizeof(m->bin_cut));
	}
	return true;
}
