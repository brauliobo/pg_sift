/*
 * col/f2/daymask.c - writer, reader, verifier, and O(1) range tester for SEC_TIME_DAYMASK (0x0223).
 */
#include "core/host.h"
#include "core/popcount.h"

#include "col/f2/daymask.h"
#include "col/granule/part/int.h"

#define DAYMASK_USECS_PER_DAY	INT64CONST(86400000000)

struct SiftDaymaskBuilder
{
	uint16		col;
	bool		is_usec;
	uint32		ng;
	uint32		gcap;
	SiftDaymaskGran *grans;
	uint8	   *payload;
	uint64		plen;
	uint64		pcap;
};

static inline int64
val_to_day(int64 v, bool is_usec)
{
	if (!is_usec)
		return v;
	/* Floor division toward -infinity so negative timestamps map to the right calendar day. */
	if (v >= 0)
		return v / DAYMASK_USECS_PER_DAY;
	return -(((-1 - v) / DAYMASK_USECS_PER_DAY) + 1);
}

static void
dm_reserve_payload(SiftDaymaskBuilder *b, uint64 extra)
{
	uint64		need = b->plen + extra;
	uint64		ncap;

	if (need <= b->pcap)
		return;
	ncap = b->pcap ? b->pcap * 2 : 256;
	while (ncap < need)
		ncap *= 2;
	ncap = Min(ncap, (uint64) MaxAllocSize);
	b->payload = b->payload ? repalloc(b->payload, (Size) ncap) : palloc((Size) ncap);
	b->pcap = ncap;
}

SiftDaymaskBuilder *
sift_daymask_begin(uint16 col, bool is_usec)
{
	SiftDaymaskBuilder *b = palloc0(sizeof(SiftDaymaskBuilder));

	b->col = col;
	b->is_usec = is_usec;
	return b;
}

void
sift_daymask_free(SiftDaymaskBuilder *b)
{
	if (b == NULL)
		return;
	if (b->grans != NULL)
		pfree(b->grans);
	if (b->payload != NULL)
		pfree(b->payload);
	pfree(b);
}

static bool
dm_append_payload(SiftDaymaskBuilder *b, SiftDaymaskGran *e, uint8 mode, uint8 count, const void *src, uint64 bytes)
{
	if (b->plen + bytes > MaxAllocSize)
		return false;
	e->mode = mode;
	e->count = count;
	e->data = b->plen;
	dm_reserve_payload(b, bytes);
	memcpy(b->payload + b->plen, src, (Size) bytes);
	b->plen += bytes;
	b->grans[b->ng++] = *e;
	return true;
}

void
sift_daymask_add_granule(SiftDaymaskBuilder *b, const SiftColIn *col, int nrows)
{
	SiftDaymaskGran e = {0};
	int64		min_d = PG_INT64_MAX;
	int64		max_d = PG_INT64_MIN;
	uint64		span_u;

	if (b == NULL)
		return;
	if (b->ng == b->gcap)
	{
		uint32		ncap = b->gcap ? b->gcap * 2 : 64;

		b->grans = b->grans ? repalloc(b->grans, (Size) ncap * sizeof(SiftDaymaskGran)) :
			palloc((Size) ncap * sizeof(SiftDaymaskGran));
		b->gcap = ncap;
	}
	if (col == NULL || col->i == NULL || nrows <= 0)
	{
		e.mode = SIFT_DM_EMPTY;
		b->grans[b->ng++] = e;
		return;
	}
	for (int r = 0; r < nrows; r++)
	{
		int64		d;

		if (col->isnull != NULL && col->isnull[r])
			continue;
		if (col->tag != NULL && col->tag[r] != 0)
		{
			e.mode = SIFT_DM_FULL;
			b->grans[b->ng++] = e;
			return;
		}
		d = val_to_day(col->i[r], b->is_usec);
		if (d < min_d)
			min_d = d;
		if (d > max_d)
			max_d = d;
	}
	if (min_d > max_d)
	{
		e.mode = SIFT_DM_EMPTY;
		b->grans[b->ng++] = e;
		return;
	}
	if (min_d < PG_INT32_MIN || min_d > PG_INT32_MAX || max_d < PG_INT32_MIN || max_d > PG_INT32_MAX)
	{
		e.mode = SIFT_DM_FULL;
		b->grans[b->ng++] = e;
		return;
	}
	span_u = (uint64) (max_d - min_d);
	if (span_u >= SIFT_DAYMASK_SPAN_CAP)
	{
		e.mode = SIFT_DM_FULL;
		b->grans[b->ng++] = e;
		return;
	}
	e.base_day = (int32) min_d;
	e.span = (uint16) span_u;
	if (span_u < 64)
	{
		uint64		mask = 0;

		for (int r = 0; r < nrows; r++)
		{
			if (col->isnull != NULL && col->isnull[r])
				continue;
			mask |= UINT64CONST(1) << (uint32) (val_to_day(col->i[r], b->is_usec) - min_d);
		}
		e.mode = SIFT_DM_INLINE;
		e.data = mask;
		b->grans[b->ng++] = e;
		return;
	}
	{
		uint64		bits[SIFT_DAYMASK_SPAN_CAP / 64] = {0};
		uint32		nwords = (uint32) ((span_u + 64) / 64);
		uint32		ndays = 0;

		for (int r = 0; r < nrows; r++)
		{
			uint32		off;

			if (col->isnull != NULL && col->isnull[r])
				continue;
			off = (uint32) (val_to_day(col->i[r], b->is_usec) - min_d);
			bits[off >> 6] |= UINT64CONST(1) << (off & 63);
		}
		for (uint32 w = 0; w < nwords; w++)
			ndays += sift_pc64(bits[w]);
		if (ndays <= SIFT_DAYMASK_SPARSE_CAP && (uint64) ndays * sizeof(uint16) < (uint64) nwords * sizeof(uint64))
		{
			uint16		offs[SIFT_DAYMASK_SPARSE_CAP];
			uint32		k = 0;
			uint64		bytes;

			for (uint32 w = 0; w < nwords; w++)
				for (uint64 m = bits[w]; m != 0 && k < SIFT_DAYMASK_SPARSE_CAP; m &= m - 1)
					offs[k++] = (uint16) (w * 64 + __builtin_ctzll(m));
			bytes = (uint64) k * sizeof(uint16);
			if (dm_append_payload(b, &e, SIFT_DM_SPARSE, (uint8) k, offs, bytes))
				return;
		}
		else
		{
			uint64		bytes = (uint64) nwords * sizeof(uint64);

			if (dm_append_payload(b, &e, SIFT_DM_BITSET, (uint8) nwords, bits, bytes))
				return;
		}
	}
	e.mode = SIFT_DM_FULL;
	e.span = 0;
	b->grans[b->ng++] = e;
}

void *
sift_daymask_finish(SiftDaymaskBuilder *b, uint64 *len)
{
	uint64		gbytes;
	uint64		total;
	SiftDaymaskHdr hdr;
	uint8	   *out;

	if (b == NULL)
	{
		*len = 0;
		return NULL;
	}
	gbytes = (uint64) b->ng * sizeof(SiftDaymaskGran);
	total = sizeof(SiftDaymaskHdr) + gbytes + b->plen;
	hdr = (SiftDaymaskHdr) {
		.magic = SIFT_DAYMASK_MAGIC,
		.version = SIFT_DAYMASK_VERSION,
		.col = b->col,
		.ngranules = b->ng,
		.flags = b->is_usec ? SIFT_DAYMASK_FLAG_USEC : 0,
		.payload_len = (uint32) b->plen,
		.pad = 0,
	};
	out = palloc((Size) total);
	memcpy(out, &hdr, sizeof(hdr));
	if (gbytes > 0)
		memcpy(out + sizeof(hdr), b->grans, (Size) gbytes);
	if (b->plen > 0)
		memcpy(out + sizeof(hdr) + gbytes, b->payload, (Size) b->plen);
	*len = total;
	sift_daymask_free(b);
	return out;
}

void
sift_daymask_add_section(SiftDaymaskBuilder **bp, SiftSecInput *secs, int *nsec)
{
	uint64		dm_len = 0;
	void	   *dm_sec;

	if (*bp == NULL)
		return;
	dm_sec = sift_daymask_finish(*bp, &dm_len);
	*bp = NULL;
	if (dm_sec != NULL && dm_len > 0)
		sift_part_add_section(secs, nsec, SEC_TIME_DAYMASK, 0, dm_sec, dm_len, false);
}

const char *
sift_daymask_open(const void *blob, uint64 len, uint32 ngranules, SiftDaymask *dm)
{
	SiftDaymaskHdr hdr;
	uint64		gbytes;

	if (blob == NULL || len < sizeof(hdr))
		return "the time daymask section is shorter than its header";
	memcpy(&hdr, blob, sizeof(hdr));
	if (hdr.magic != SIFT_DAYMASK_MAGIC || hdr.version != SIFT_DAYMASK_VERSION || (hdr.flags & ~SIFT_DAYMASK_FLAG_USEC) != 0)
		return "the time daymask section has an unknown magic, version, or flags";
	gbytes = (uint64) hdr.ngranules * sizeof(SiftDaymaskGran);
	if (hdr.ngranules != ngranules || len != sizeof(hdr) + gbytes + hdr.payload_len)
		return "the time daymask section header does not match its length or granules";
	*dm = (SiftDaymask) {
		.grans = (const SiftDaymaskGran *) ((const uint8 *) blob + sizeof(hdr)),
		.payload = (const uint8 *) blob + sizeof(hdr) + gbytes,
		.ngranules = hdr.ngranules,
		.payload_len = hdr.payload_len,
		.col = hdr.col,
		.is_usec = (hdr.flags & SIFT_DAYMASK_FLAG_USEC) != 0,
	};
	return NULL;
}

const char *
sift_daymask_verify(const void *blob, uint64 len, uint32 ngranules)
{
	SiftDaymask dm;
	const char *err = sift_daymask_open(blob, len, ngranules, &dm);

	if (err != NULL)
		return err;
	for (uint32 g = 0; g < dm.ngranules; g++)
	{
		SiftDaymaskGran e;

		memcpy(&e, &dm.grans[g], sizeof(e));
		switch (e.mode)
		{
			case SIFT_DM_EMPTY:
			case SIFT_DM_FULL:
				break;
			case SIFT_DM_INLINE:
				if (e.span >= 64)
					return "an inline time daymask granule has span >= 64";
				break;
			case SIFT_DM_SPARSE:
				{
					uint64		bytes = (uint64) e.count * sizeof(uint16);
					uint16		prev = 0;

					if (e.count == 0 || e.count > SIFT_DAYMASK_SPARSE_CAP || e.span >= SIFT_DAYMASK_SPAN_CAP)
						return "a sparse time daymask granule has invalid count or span";
					if (e.data > dm.payload_len || bytes > dm.payload_len - e.data)
						return "a sparse time daymask granule extends past payload";
					for (uint32 i = 0; i < e.count; i++)
					{
						uint16		off;

						memcpy(&off, dm.payload + e.data + i * sizeof(uint16), sizeof(uint16));
						if (off > e.span || (i > 0 && off <= prev))
							return "a sparse time daymask granule offsets are out of order";
						prev = off;
					}
				}
				break;
			case SIFT_DM_BITSET:
				{
					uint32		need = (uint32) ((e.span + 64) / 64);
					uint64		bytes = (uint64) e.count * sizeof(uint64);

					if (e.span >= SIFT_DAYMASK_SPAN_CAP || e.count != need)
						return "a bitset time daymask granule has invalid word count";
					if (e.data > dm.payload_len || bytes > dm.payload_len - e.data)
						return "a bitset time daymask granule extends past payload";
				}
				break;
			default:
				return "a time daymask granule has an unknown mode";
		}
	}
	return NULL;
}

void *
sift_daymask_concat(const void *const *blobs, const uint64 *lens, int n, uint64 *len)
{
	SiftDaymaskHdr first;
	uint64		total_ng = 0;
	uint64		total_plen = 0;
	uint64		gbytes;
	uint64		total;
	uint8	   *out;
	SiftDaymaskGran *dst_g;
	uint8	   *dst_p;
	uint64		poff = 0;

	if (n <= 0 || blobs == NULL || lens == NULL || lens[0] < sizeof(first))
		return NULL;
	memcpy(&first, blobs[0], sizeof(first));
	for (int i = 0; i < n; i++)
	{
		SiftDaymaskHdr h;

		if (blobs[i] == NULL || lens[i] < sizeof(h))
			return NULL;
		memcpy(&h, blobs[i], sizeof(h));
		if (h.magic != SIFT_DAYMASK_MAGIC || h.version != SIFT_DAYMASK_VERSION ||
			h.col != first.col || h.flags != first.flags ||
			lens[i] != sizeof(h) + (uint64) h.ngranules * sizeof(SiftDaymaskGran) + h.payload_len)
			return NULL;
		total_ng += h.ngranules;
		total_plen += h.payload_len;
	}
	if (total_ng > PG_UINT32_MAX || total_plen > PG_UINT32_MAX)
		return NULL;
	gbytes = total_ng * sizeof(SiftDaymaskGran);
	total = sizeof(SiftDaymaskHdr) + gbytes + total_plen;
	out = palloc((Size) total);
	first.ngranules = (uint32) total_ng;
	first.payload_len = (uint32) total_plen;
	memcpy(out, &first, sizeof(first));
	dst_g = (SiftDaymaskGran *) (out + sizeof(first));
	dst_p = out + sizeof(first) + gbytes;
	for (int i = 0; i < n; i++)
	{
		SiftDaymaskHdr h;
		const SiftDaymaskGran *src_g;
		const uint8 *src_p;

		memcpy(&h, blobs[i], sizeof(h));
		src_g = (const SiftDaymaskGran *) ((const uint8 *) blobs[i] + sizeof(h));
		src_p = (const uint8 *) blobs[i] + sizeof(h) + (uint64) h.ngranules * sizeof(SiftDaymaskGran);
		for (uint32 g = 0; g < h.ngranules; g++)
		{
			SiftDaymaskGran e;

			memcpy(&e, &src_g[g], sizeof(e));
			if (e.mode == SIFT_DM_SPARSE || e.mode == SIFT_DM_BITSET)
				e.data += poff;
			*dst_g++ = e;
		}
		if (h.payload_len > 0)
		{
			memcpy(dst_p + poff, src_p, h.payload_len);
			poff += h.payload_len;
		}
	}
	*len = total;
	return out;
}

static inline uint64
bit_range_mask64(uint32 lo, uint32 hi)
{
	uint64		hi_mask = hi >= 63 ? ~UINT64CONST(0) : (UINT64CONST(1) << (hi + 1)) - 1;
	uint64		lo_mask = lo == 0 ? ~UINT64CONST(0) : ~((UINT64CONST(1) << lo) - 1);

	return hi_mask & lo_mask;
}

bool
sift_daymask_overlaps(const SiftDaymask *dm, uint32 g, int64 lo_val, int64 hi_val)
{
	SiftDaymaskGran e;
	int64		lo_d;
	int64		hi_d;
	uint32		r0;
	uint32		r1;

	if (dm == NULL || g >= dm->ngranules)
		return true;
	if (lo_val > hi_val)
		return false;
	memcpy(&e, &dm->grans[g], sizeof(e));
	if (e.mode == SIFT_DM_EMPTY)
		return false;
	if (e.mode == SIFT_DM_FULL)
		return true;
	lo_d = val_to_day(lo_val, dm->is_usec);
	hi_d = val_to_day(hi_val, dm->is_usec);
	if (hi_d < (int64) e.base_day || lo_d > (int64) e.base_day + e.span)
		return false;
	r0 = lo_d <= (int64) e.base_day ? 0 : (uint32) (lo_d - (int64) e.base_day);
	r1 = hi_d >= (int64) e.base_day + e.span ? e.span : (uint32) (hi_d - (int64) e.base_day);
	if (e.mode == SIFT_DM_INLINE)
		return (e.data & bit_range_mask64(r0, r1)) != 0;
	if (e.mode == SIFT_DM_SPARSE)
	{
		const uint8 *p = dm->payload + e.data;

		for (uint32 i = 0; i < e.count; i++)
		{
			uint16		off;

			memcpy(&off, p + i * sizeof(uint16), sizeof(uint16));
			if (off >= r0 && off <= r1)
				return true;
			if (off > r1)
				return false;
		}
		return false;
	}
	if (e.mode == SIFT_DM_BITSET)
	{
		const uint8 *p = dm->payload + e.data;
		uint32		w0 = r0 >> 6;
		uint32		w1 = r1 >> 6;

		for (uint32 w = w0; w <= w1 && w < e.count; w++)
		{
			uint64		word;
			uint32		b0 = (w == w0) ? (r0 & 63) : 0;
			uint32		b1 = (w == w1) ? (r1 & 63) : 63;

			memcpy(&word, p + (Size) w * sizeof(uint64), sizeof(uint64));
			if ((word & bit_range_mask64(b0, b1)) != 0)
				return true;
		}
		return false;
	}
	return true;
}
