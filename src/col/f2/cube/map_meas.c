#include "postgres.h"

#include <math.h>

#include "mb/pg_wchar.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/meta.h"

typedef struct MapMeasureWire
{
	uint16		slot;
	uint16		val_leaf;
	uint16		key_leaf;
	uint16		key_len;
	uint32		key_off;
	uint32		flags;
	double		bin_cut[2];
} MapMeasureWire;

StaticAssertDecl(sizeof(MapMeasureWire) == 32, "scope map measure wire size");

void
sift_scope_map_meas_write(StringInfo out, const SiftScopeMapMeasures *maps)
{
	const uint16 hdr[2] = {maps->n, maps->built_n != 0 && maps->built_n < maps->n ? maps->built_n : 0};
	uint32		off = 0;

	appendBinaryStringInfo(out, (const char *) hdr, sizeof(hdr));
	for (int i = 0; i < maps->n; i++)
	{
		const SiftScopeMapMeasure *m = &maps->entry[i];
		const MapMeasureWire w = {
			.slot = m->slot,
			.val_leaf = m->val_leaf,
			.key_leaf = m->key_leaf,
			.key_len = strlen(m->key),
			.key_off = off,
			.flags = (m->has_bins ? SIFT_MAP_MEAS_BINS : 0U) | (m->complete ? SIFT_MAP_MEAS_COMPLETE : 0U),
			.bin_cut = {m->bin_cut[0], m->bin_cut[1]}
		};

		appendBinaryStringInfo(out, (const char *) &w, sizeof(w));
		off += w.key_len;
	}
	for (int i = 0; i < maps->n; i++)
		appendBinaryStringInfo(out, maps->entry[i].key, strlen(maps->entry[i].key));
}

bool
sift_scope_map_meas_read(SiftScopeMapMeasures *maps, const SiftScopeSection *sec)
{
	uint16		hdr[2];
	MapMeasureWire wire[SIFT_SCOPE_MEAS_CAP];
	uint64		pool, off = 0;

	if (sec->len < sizeof(hdr))
		return false;
	sift_scope_bytes_read(sec, 0, sizeof(hdr), hdr);
	if (hdr[0] == 0 || hdr[0] > SIFT_SCOPE_MEAS_CAP || hdr[1] >= hdr[0])
		return false;
	pool = sizeof(hdr) + hdr[0] * sizeof(*wire);
	if (pool > sec->len)
		return false;
	sift_scope_bytes_read(sec, sizeof(hdr), pool - sizeof(hdr), wire);
	for (int i = 0; i < hdr[0]; i++)
	{
		const MapMeasureWire *w = &wire[i];
		SiftScopeMapMeasure *m = &maps->entry[i];

		if (w->slot >= SIFT_SCOPE_MEAS_CAP || w->slot != wire[0].slot + i || w->key_leaf == w->val_leaf ||
			w->key_len >= sizeof(m->key) || w->key_off != off || w->key_len > sec->len - pool - off ||
			(w->flags & ~(SIFT_MAP_MEAS_BINS | SIFT_MAP_MEAS_COMPLETE)) != 0 ||
			(hdr[1] != 0 && i >= hdr[1] && (!(w->flags & SIFT_MAP_MEAS_COMPLETE) || w->key_len == 0)) ||
			((w->flags & SIFT_MAP_MEAS_BINS) && (!isfinite(w->bin_cut[0]) || !isfinite(w->bin_cut[1]) || !(w->bin_cut[0] < w->bin_cut[1]))))
			return false;
		*m = (SiftScopeMapMeasure) {
			.slot = w->slot,
			.val_leaf = w->val_leaf,
			.key_leaf = w->key_leaf,
			.has_bins = (uint8) ((w->flags & SIFT_MAP_MEAS_BINS) != 0),
			.complete = (uint8) ((w->flags & SIFT_MAP_MEAS_COMPLETE) != 0),
			.bin_cut = {w->bin_cut[0], w->bin_cut[1]}
		};
		memcpy(maps->slot_cut[w->slot], w->bin_cut, sizeof(w->bin_cut));
		sift_scope_bytes_read(sec, pool + off, w->key_len, m->key);
		if (memchr(m->key, 0, w->key_len) != NULL || pg_encoding_verifymbstr(PG_UTF8, m->key, w->key_len) != w->key_len)
			return false;
		off += w->key_len;
	}
	maps->n = hdr[0];
	maps->built_n = hdr[1] != 0 ? hdr[1] : hdr[0];
	return pool + off == sec->len;
}

/* A cube of a node written before the map measures grew: the later measures of a leaf have the kind of its first one */
void
sift_scope_meta_fit(const SiftScopeMeta *m, SiftScopeCubeAcc *a)
{
	const SiftScopeMapMeasures *maps = &m->map_meas;
	SiftScopeShape to = a->shape;

	if (maps->n == 0 || m->list_meas.n != 0 || a->shape.nmeas == 0 || a->shape.nmeas >= maps->entry[0].slot + maps->n)
		return;
	to.nmeas = maps->entry[0].slot + maps->n;
	for (int i = 0; i < maps->n; i++)
	{
		const SiftScopeMapMeasure *e = &maps->entry[i];
		int			first = 0;

		while (maps->entry[first].val_leaf != e->val_leaf)
			first++;
		if (e->slot < a->shape.nmeas)
			continue;
		if (sift_mm_test(a->shape.float_meas, maps->entry[first].slot))
			sift_mm_set(&to.float_meas, e->slot);
		if (sift_mm_test(a->shape.bin_meas, maps->entry[first].slot))
			sift_mm_set(&to.bin_meas, e->slot);
	}
	sift_scube_widen(a, &to);
}

void
sift_scope_base_bins_of(SiftMeasMask bin_meas, const double (*bin_cut)[2], const SiftScopeMapMeasures *maps, SiftScopeBaseBins *out)
{
	SiftMeasMask map_mask = SIFT_MM_ZERO;

	memset(out, 0, sizeof(*out));
	for (int i = 0; maps != NULL && i < maps->n; i++)
		sift_mm_set(&map_mask, maps->entry[i].slot);
	out->bin_meas = sift_mm_andnot(bin_meas, map_mask);
	if (bin_cut == NULL)
		return;
	for (int m = 0; m < SIFT_SCOPE_MEAS_CAP; m++)
		if (sift_mm_test(out->bin_meas, (uint32) m))
			memcpy(out->bin_cut[m], bin_cut[m], sizeof(out->bin_cut[m]));
}

void
sift_scope_base_bins_write(StringInfo out, const SiftScopeBaseBins *bins)
{
	if (!sift_mm_has_high32(bins->bin_meas))
	{
		const SiftScopeBaseBinsHdr hdr = {.bin_meas = sift_mm_low32(bins->bin_meas)};

		appendBinaryStringInfo(out, (const char *) &hdr, sizeof(hdr));
	}
	else
	{
		const SiftScopeBaseBinsHdr hdr = {.bin_meas = 0, .pad = SIFT_SCOPE_MEAS_WORDS};

		appendBinaryStringInfo(out, (const char *) &hdr, sizeof(hdr));
		appendBinaryStringInfo(out, (const char *) bins->bin_meas.w, sizeof(bins->bin_meas.w));
	}
	for (int m = 0; m < SIFT_SCOPE_MEAS_CAP; m++)
		if (sift_mm_test(bins->bin_meas, (uint32) m))
			appendBinaryStringInfo(out, (const char *) bins->bin_cut[m], sizeof(bins->bin_cut[m]));
}

bool
sift_scope_base_bins_read(SiftScopeBaseBins *bins, SiftScopeMapMeasures *maps, const SiftScopeSection *sec)
{
	SiftScopeBaseBinsHdr hdr;
	SiftMeasMask bm = SIFT_MM_ZERO;
	uint64		off = sizeof(hdr);

	memset(bins, 0, sizeof(*bins));
	if (sec->len < sizeof(hdr))
		return false;
	sift_scope_bytes_read(sec, 0, sizeof(hdr), &hdr);
	if (hdr.pad == 0)
		bm = sift_mm_from_u32(hdr.bin_meas);
	else
	{
		if (hdr.bin_meas != 0 || hdr.pad > SIFT_SCOPE_MEAS_WORDS ||
			sec->len < sizeof(hdr) + (uint64) hdr.pad * sizeof(uint64))
			return false;
		sift_scope_bytes_read(sec, off, (uint64) hdr.pad * sizeof(uint64), bm.w);
		off += (uint64) hdr.pad * sizeof(uint64);
	}
	if (sec->len != off + (uint64) sift_mm_popcount(bm) * sizeof(double) * 2)
		return false;
	for (int m = 0; m < SIFT_SCOPE_MEAS_CAP; m++)
	{
		if (!sift_mm_test(bm, (uint32) m))
			continue;
		if (maps->n > 0 && m >= maps->entry[0].slot)
			return false;
		sift_scope_bytes_read(sec, off, sizeof(bins->bin_cut[m]), bins->bin_cut[m]);
		if (!isfinite(bins->bin_cut[m][0]) || !isfinite(bins->bin_cut[m][1]) || !(bins->bin_cut[m][0] < bins->bin_cut[m][1]))
			return false;
		memcpy(maps->slot_cut[m], bins->bin_cut[m], sizeof(bins->bin_cut[m]));
		off += sizeof(bins->bin_cut[m]);
	}
	bins->bin_meas = bm;
	return off == sec->len;
}
