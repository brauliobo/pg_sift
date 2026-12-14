#include "postgres.h"

#include "col/f2/cube/emit_stream.h"
#include "col/f2/scope/chunk_tree.h"

static int
plane_span_cmp(const void *a, const void *b)
{
	const ScopePlaneSpan *x = a,
			   *y = b;

	return x->off < y->off ? -1 : x->off > y->off;
}

static bool
footer_span_sec(const SiftScopeSection *obj, const SiftScopeSecEntry *e, uint32 width, ScopePlaneSpan *span, bool *emit)
{
	uint32		f[2];
	uint64		extra,
				span_off,
				span_bytes;

	*emit = false;
	if (e->len < 16)
		return false;
	sift_scope_chunk_raw_read(obj, e->off + e->len - 16, sizeof(f), f);
	extra = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0 ? (uint64) f[0] * sizeof(uint32) : 0;
	span_bytes = (uint64) f[0] * width;
	if (span_bytes > e->len - 16 || extra > e->len - 16 - span_bytes)
		return false;
	span_off = e->off + e->len - 16 - extra - span_bytes;
	/* ScopePlaneSpan.off is uint32 on disk: skip transposition past 4 GiB */
	if (span_off <= UINT32_MAX && span_bytes <= UINT32_MAX - span_off)
	{
		*span = (ScopePlaneSpan) {.off = (uint32) span_off,.nrec = f[0],.width = width};
		*emit = true;
	}
	return true;
}

int
sift_scope_plane_spans(const SiftScopeSection *obj, ScopePlaneSpan *spans)
{
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	SiftScopeMetaHeader hdr = {0};
	uint32		ring;
	int			n = 0;

	if (obj->len < sizeof(tr))
		return -1;
	sift_scope_chunk_raw_read(obj, obj->len - sizeof(tr), sizeof(tr), &tr);
	if (tr.magic != SIFT_SCOPE_META_MAGIC || tr.nsec > SIFT_SCOPE_SECTIONS_CAP ||
		tr.dir_off > obj->len - sizeof(tr) || obj->len - sizeof(tr) - tr.dir_off != (uint64) tr.nsec * sizeof(*dir))
		return -1;
	sift_scope_chunk_raw_read(obj, tr.dir_off, tr.nsec * sizeof(*dir), dir);
	for (uint32 i = 0; i < tr.nsec; i++)
		if (dir[i].tag == SEC_SCOPE_HDR && dir[i].len >= sizeof(hdr))
			sift_scope_chunk_raw_read(obj, dir[i].off, sizeof(hdr), &hdr);
	if (hdr.magic != SIFT_SCOPE_META_MAGIC)
		return -1;
	ring = (hdr.flags & SIFT_SMETA_TOPK_WIDE) ? sizeof(SiftScopeTopKEntryWide) : sizeof(SiftScopeTopKEntry);
	for (uint32 i = 0; i < tr.nsec; i++)
	{
		bool		ok = true;
		bool		emit = false;

		switch (dir[i].tag)
		{
			case SEC_SCOPE_L0_SLICE:
				ok = footer_span_sec(obj, &dir[i], sizeof(SiftScopeL0SliceEntry), &spans[n], &emit);
				n += emit;
				break;
			case SEC_SCOPE_L1:
				ok = footer_span_sec(obj, &dir[i], sizeof(SiftScopeL1Node), &spans[n], &emit);
				n += emit;
				break;
			case SEC_SCOPE_L2:
				ok = footer_span_sec(obj, &dir[i], sizeof(SiftScopeL2Root), &spans[n], &emit);
				n += emit;
				break;
			case SEC_SCOPE_TOPK:
				if (dir[i].flags == 0)
				{
					uint64		nrec = dir[i].len / ring;

					if (dir[i].off <= UINT32_MAX && nrec <= UINT32_MAX && nrec * ring <= UINT32_MAX - dir[i].off)
						spans[n++] = (ScopePlaneSpan) {.off = (uint32) dir[i].off, .nrec = (uint32) nrec, .width = ring};
				}
				else if (dir[i].flags == SIFT_SEC_TOPK_BLOCKS && dir[i].len >= sizeof(SiftScopeTopKBlock))
				{
					SiftScopeTopKBlock end;
					const uint64 body = dir[i].len - ((hdr.nkeys + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK + 1) * sizeof(end);
					const uint64 nrec = body / ring;

					sift_scope_chunk_raw_read(obj, dir[i].off + dir[i].len - sizeof(end), sizeof(end), &end);
					if (end.raw_off == body && end.stored_off == body &&
						dir[i].off <= UINT32_MAX && nrec <= UINT32_MAX && nrec * ring <= UINT32_MAX - dir[i].off)
						spans[n++] = (ScopePlaneSpan) {.off = (uint32) dir[i].off, .nrec = (uint32) nrec, .width = ring};
				}
				break;
			case SEC_SCOPE_ENT_ROUTE:
			case SEC_SCOPE_MEMBER_KEYS:
				if (dir[i].len >= sizeof(SiftEntRouteHeader) && n + 2 <= SIFT_SCOPE_SECTIONS_CAP)
				{
					SiftEntRouteHeader rh;

					sift_scope_chunk_raw_read(obj, dir[i].off, sizeof(rh), &rh);
					if (rh.magic == SIFT_ENT_ROUTE_MAGIC && rh.version == SIFT_ENT_ROUTE_VER && rh.nentities > 0)
					{
						const uint64 ids_off = dir[i].off + sizeof(rh) +
							(uint64) 8 * rh.nhome_keys + (uint64) 8 * rh.nfences;
						const uint64 refs_off = ids_off + (uint64) 8 * rh.nentities;
						const uint64 refs_end = refs_off + (uint64) 4 * rh.nentities;

						if (refs_end <= dir[i].off + dir[i].len && refs_end <= UINT32_MAX)
						{
							spans[n++] = (ScopePlaneSpan) {.off = (uint32) ids_off, .nrec = rh.nentities, .width = 8};
							spans[n++] = (ScopePlaneSpan) {.off = (uint32) refs_off, .nrec = rh.nentities, .width = 4};
						}
					}
				}
				break;
		}
		if (!ok)
			return -1;
	}
	if (n > 1)
		qsort(spans, n, sizeof(*spans), plane_span_cmp);
	return n;
}
