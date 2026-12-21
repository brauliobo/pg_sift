/* L1 exact-delta byte transposition and LZ4 hot-header packing for Format 2 scope chunks. */
#include "postgres.h"

#include "col/compress.h"
#include "col/f2/cube/wire.h"
#include "col/f2/scope/chunk_tree.h"

bool
sift_scope_l1_exact_delta(char *to, const char *from, uint64 off, uint32 len, uint64 cold_end,
						  const ScopePlaneSpan *spans, uint32 nspans, bool put)
{
	const ScopePlaneSpan *l1_span = NULL;
	uint64		footer_off,
				pool_len = 0,
				padded_pool,
				l1_off;
	uint32		footer_nrec = 0,
				footer_flags = 0;
	bool		moved = false;

	for (uint32 i = 0; i < nspans; i++)
		if (spans[i].width == sizeof(SiftScopeL1Node) && (uint64) spans[i].off < cold_end)
		{
			l1_span = &spans[i];
			break;
		}
	if (l1_span == NULL || l1_span->nrec == 0)
		return false;
	footer_off = (uint64) l1_span->off + (uint64) l1_span->nrec * sizeof(SiftScopeL1Node);
	if ((uint64) l1_span->off < off || footer_off + 16 > off + len)
		return false;
	memcpy(&footer_nrec, from + (footer_off - off), sizeof(footer_nrec));
	memcpy(&footer_flags, from + (footer_off - off) + 4, sizeof(footer_flags));
	memcpy(&pool_len, from + (footer_off - off) + 8, sizeof(pool_len));
	if (footer_nrec != l1_span->nrec || (footer_flags & SIFT_SEC_FOOTER_OFF64) != 0 || pool_len > l1_span->off)
		return false;
	padded_pool = (pool_len + 7) & ~UINT64CONST(7);
	if (padded_pool > l1_span->off)
		return false;
	l1_off = (uint64) l1_span->off - padded_pool;
	if (l1_off < off)
		return false;
	for (uint32 r = 0; r < l1_span->nrec; r++)
	{
		SiftScopeL1Node nd;
		uint32		nm,
					at;
		uint64		stack_buf[SIFT_SCOPE_EXACT_MEMBERS];
		uint64	   *tmp;

		memcpy(&nd, from + ((uint64) l1_span->off - off) + (uint64) r * sizeof(nd), sizeof(nd));
		if (nd.bloom_len == 0 || (nd.flags & SIFT_L1_HAS_BLOOM) || (nd.bloom_len & 7) != 0)
			continue;
		nm = nd.bloom_len / 8;
		if (nm <= 1 || (uint64) nd.bloom_off + nd.bloom_len > pool_len)
			continue;
		if (!moved)
		{
			if (to != from)
				memcpy(to, from, len);
			moved = true;
		}
		at = (uint32) (l1_off + nd.bloom_off - off);
		tmp = nm <= SIFT_SCOPE_EXACT_MEMBERS ? stack_buf : palloc((Size) nm * sizeof(uint64));
		if (put)
		{
			uint64		prev = 0;

			for (uint32 j = 0; j < nm; j++)
			{
				uint64		v;

				memcpy(&v, from + at + (Size) j * 8, 8);
				tmp[j] = v - prev;
				prev = v;
			}
			for (uint32 j = 0; j < nm; j++)
				for (uint32 b = 0; b < 8; b++)
					to[at + b * nm + j] = ((const char *) tmp)[(Size) j * 8 + b];
		}
		else
		{
			uint64		acc = 0;

			for (uint32 j = 0; j < nm; j++)
				for (uint32 b = 0; b < 8; b++)
					((char *) tmp)[(Size) j * 8 + b] = from[at + b * nm + j];
			for (uint32 j = 0; j < nm; j++)
			{
				acc += tmp[j];
				memcpy(to + at + (Size) j * 8, &acc, 8);
			}
		}
		if (tmp != stack_buf)
			pfree(tmp);
	}
	return moved;
}

void
sift_scope_lz4_pack(const char *raw, uint64 len, StringInfo out)
{
	const Size	cap = len > 0 && sift_colz_available(SIFT_CC_ALG_LZ4) ? sift_colz_bound(SIFT_CC_ALG_LZ4, len) : 0;
	Size		clen = 0;
	char	   *packed = NULL;

	if (len >= MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary hot header exceeds size limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
	initStringInfo(out);
	if (cap > 0 && cap <= MaxAllocSize)
	{
		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 9, raw, len, packed, cap);
	}
	if (clen > 0 && clen < (Size) len)
		appendBinaryStringInfo(out, packed, (int) clen);
	else
		appendBinaryStringInfo(out, raw, (int) len);
	if (packed != NULL)
		pfree(packed);
}
