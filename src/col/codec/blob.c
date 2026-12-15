/*
 * col/codec/blob.c - the string list and bit vector blobs of the chunk codec.
 */

#include "col/codec/int.h"
#include "col/compress.h"
#include "core/popcount.h"
#include "core/par/sbuf.h"

#define CC_STRS_MAGIC	0xC6
#define CC_BITS_MAGIC	0xC7

enum
{
	CCB_ZEROS,
	CCB_ONES,
	CCB_RAW,
	CCB_SET,					/* positions of the set bits */
	CCB_CLEAR					/* positions of the clear bits */
};

/*
 * String list: 8-byte header (magic, version, u32 n, u32 length of the lengths node), the lengths node (an integer chunk node, cold), then
 * the bytes: u32 form (0 raw, else the algorithm id), u32 rawlen, u32 clen, data padded to 8.
 */
static bool
put_strs(StringInfo out, const uint32 *off, const char *bytes, uint32 n, const SiftCcPolicy *pol, SiftCcScan *scan, const void *cdict)
{
	CcW			w = {pol, SIFT_CC_INT};
	int64	   *lens;
	StringInfoData ln;
	uint32		total = n ? off[n] - off[0] : 0;
	CcZTry		z;
	const uint8 *src = (const uint8 *) bytes + (n ? off[0] : 0);
	bool		wrapped;

	check_policy(pol);
	if (cdict != NULL)
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_ZSTD, total);

		if (total == 0)
			return false;
		z.alg = SIFT_CC_ALG_ZSTD_DICT;
		z.len = sift_colz_compress_zdict(cdict, src, total, z.buf = sift_alloc(cap), cap);
		if (z.len == 0 || z.len >= (uint64) total * 95 / 100)
		{
			sift_free(z.buf);
			return false;
		}
		wrapped = true;
	}
	else
		wrapped = scan ? wrap_choose_scan(&w, src, total, &z, scan) : wrap_choose(&w, src, total, CCR_COLD, &z);
	lens = sift_alloc(sizeof(int64) * (n + 1));
	for (uint32 i = 0; i < n; i++)
		lens[i] = off[i + 1] - off[i];
	sift_sb_init(&ln);
	enc_node(&w, &ln, lens, n, SIFT_CC_MAXDEPTH - 1, CCR_COLD);
	put32(out, (CC_STRS_MAGIC | (SIFT_CC_VERSION << 8)));
	put32(out, n);
	put32(out, (uint32) ln.len);
	put32(out, total);
	sift_sb_append(out, ln.data, ln.len);
	if (wrapped)
	{
		put32(out, (uint32) z.alg);
		put32(out, (uint32) z.len);
		sift_sb_append(out, z.buf, (int) z.len);
		sift_free(z.buf);
	}
	else
	{
		put32(out, 0);
		put32(out, total);
		sift_sb_append(out, (const char *) src, (int) total);
	}
	sift_sb_pad8(out);
	sift_free(lens);
	sift_free(ln.data);
	return cdict != NULL;
}

void
sift_cc_encode_strs(StringInfo out, const uint32 *off, const char *bytes, uint32 n, const SiftCcPolicy *pol, SiftCcScan *scan)
{
	(void) put_strs(out, off, bytes, n, pol, scan, NULL);
}

bool
sift_cc_encode_strs_dict(StringInfo out, const uint32 *off, const char *bytes, uint32 n, const SiftCcPolicy *pol, const void *cdict)
{
	return put_strs(out, off, bytes, n, pol, NULL, cdict);
}

void
sift_cc_decode_strs(MemoryContext mcxt, const uint8 *blob, Size len, uint32 want, uint32 min_n, Size min_bytes, uint32 **off, char **bytes)
{
	sift_cc_decode_strs_dict(mcxt, blob, len, want, min_n, min_bytes, off, bytes, NULL);
}

static uint32
strs_size(const uint8 *blob, Size len, uint32 want, uint32 *ll)
{
	uint32		total;

	if (len < 24 || (len & 7) || ((uintptr_t) blob & 7) || get32(blob) != (CC_STRS_MAGIC | (SIFT_CC_VERSION << 8)))
		CC_CORRUPT("bad string list header");
	*ll = get32(blob + 8);
	total = get32(blob + 12);
	if (get32(blob + 4) != want || want > SIFT_CC_MAXROWS || (*ll & 7) || (uint64) *ll + 24 > len || (uint64) total + 1 > MaxAllocSize)
		CC_CORRUPT("bad string list sizes");
	return total;
}

uint32
sift_cc_strs_bytes(const uint8 *blob, Size len, uint32 n)
{
	uint32		ll;

	return strs_size(blob, len, n, &ll);
}

static void
decode_strs(MemoryContext mcxt, const uint8 *blob, Size len, uint32 n, uint32 min_n, Size min_bytes,
			uint32 **off, char **bytes, const void *ddict, bool into)
{
	uint32		ll,
				total = strs_size(blob, len, n, &ll),
				form,
				clen;
	CcNode	   *nd;
	uint32	   *lens,
			   *o;
	char	   *b;
	size_t		u,
				pos;
	uint64		sum = 0;

	if (into && (Size) total + 1 > min_bytes)
		CC_CORRUPT("string list exceeds its output buffer");
	nd = parse_node(NULL, SIFT_CC_INT, blob + 16, ll, n, 0, &u);
	if (u != ll)
		CC_CORRUPT("string lengths node does not match");
	pos = 16 + (size_t) ll;
	form = get32(blob + pos);
	clen = get32(blob + pos + 4);
	pos += 8;
	if ((uint64) pos + CC_RUP8(clen) != len)
		CC_CORRUPT("string list length does not match");
	if (form == 0 && clen != total)
		CC_CORRUPT("raw string bytes length does not match");
	lens = sift_alloc(sizeof(uint32) * CC_CAP32(n));
	nd_u32(nd, 0, lens);
	o = into ? *off : cc_alloc(mcxt, sizeof(uint32) * ((size_t) Max(n, min_n) + 1));
	b = into ? *bytes : cc_alloc(mcxt, Max((size_t) total + 1, min_bytes));
	o[0] = 0;
	for (uint32 i = 0; i < n; i++)
	{
		sum += lens[i];
		if (sum > total)
			CC_CORRUPT("string lengths exceed the bytes");
		o[i + 1] = (uint32) sum;
	}
	if (sum != total)
		CC_CORRUPT("string lengths do not add up");
	if (form == 0)
		memcpy(b, blob + pos, total);
	else if (form == SIFT_CC_ALG_ZSTD_DICT)
	{
		if (!sift_colz_available(SIFT_CC_ALG_ZSTD))
			SIFT_FAIL_UNSUPPORTED(CC_UPGRADE_HINT, "string list uses zstd dictionary compression, which this build does not provide");
		if (ddict == NULL || !sift_colz_decompress_zdict(ddict, blob + pos, clen, b, total))
			CC_CORRUPT("string bytes of a part dictionary are damaged or the part has none");
	}
	else
	{
		if (!sift_colz_available((int) form))
			SIFT_FAIL_UNSUPPORTED(CC_UPGRADE_HINT, "string list uses compression algorithm %u, which this build does not provide", form);
		if (!sift_colz_decompress((int) form, blob + pos, clen, b, total))
			CC_CORRUPT("compressed string bytes are damaged");
	}
	b[total] = 0;
	*off = o;
	*bytes = b;
	sift_free(lens);
	if (!sift_arena_scoped())
		cc_node_free(nd);
}

void
sift_cc_decode_strs_dict(MemoryContext mcxt, const uint8 *blob, Size len, uint32 n, uint32 min_n, Size min_bytes, uint32 **off, char **bytes, const void *ddict)
{
	decode_strs(mcxt, blob, len, n, min_n, min_bytes, off, bytes, ddict, false);
}

void
sift_cc_decode_strs_into(const uint8 *blob, Size len, uint32 n, uint32 *off, char *bytes, Size capacity)
{
	decode_strs(NULL, blob, len, n, n, capacity, &off, &bytes, NULL, true);
}

/*
 * Bit vector: 8-byte header (magic, form, u16 pad, u32 nbits); raw: the bytes padded to 8; positions: u32 count, u32 node length, the node.
 */
void
sift_cc_encode_bits(StringInfo out, const uint64 *words, uint32 nbits, const SiftCcPolicy *pol)
{
	uint64		set = 0;
	uint32		nw = (nbits + 63) / 64;
	size_t		rawsz = CC_RUP8((nbits + 7) / 8);
	int			form = CCB_RAW;
	int64	   *pos = NULL;
	uint32		npos = 0;
	StringInfoData node;
	CcW			w = {pol, SIFT_CC_INT};
	char		h[8] = {0};

	check_policy(pol);
	for (uint32 i = 0; i < nw; i++)
		set += sift_pc64(i == nw - 1 && nbits % 64 ? words[i] & ((UINT64CONST(1) << (nbits % 64)) - 1) : words[i]);
	node.data = NULL;
	if (set == 0)
		form = CCB_ZEROS;
	else if (set == nbits)
		form = CCB_ONES;
	else if (set * 16 <= nbits || (nbits - set) * 16 <= nbits)
	{
		bool		want = set * 2 <= nbits;

		pos = sift_alloc(sizeof(int64) * (want ? set : nbits - set));
		for (uint32 i = 0; i < nbits; i++)
			if ((((words[i / 64] >> (i % 64)) & 1) != 0) == want)
				pos[npos++] = i;
		sift_sb_init(&node);
		enc_node(&w, &node, pos, npos, SIFT_CC_MAXDEPTH - 1, CCR_COLD);
		if (8 + node.len < rawsz)
			form = want ? CCB_SET : CCB_CLEAR;
	}
	h[0] = (char) CC_BITS_MAGIC;
	h[1] = (char) form;
	memcpy(h + 4, &nbits, 4);
	sift_sb_append(out, h, 8);
	if (form == CCB_RAW)
	{
		uint32		nb = (nbits + 7) / 8;
		char	   *raw = sift_alloc0(rawsz + 8);

		for (uint32 i = 0; i < nb; i++)
			raw[i] = (char) (words[i / 8] >> (8 * (i % 8)));
		if (nbits % 8)
			raw[nb - 1] &= (char) ((1 << (nbits % 8)) - 1);
		sift_sb_append(out, raw, (int) rawsz);
		sift_free(raw);
	}
	else if (form == CCB_SET || form == CCB_CLEAR)
	{
		put32(out, npos);
		put32(out, (uint32) node.len);
		sift_sb_append(out, node.data, node.len);
	}
	if (pos)
		sift_free(pos);
	if (node.data)
		sift_free(node.data);
}

void
sift_cc_decode_bits(const uint8 *blob, Size len, uint32 nbits, uint64 *words)
{
	uint32		nw = (nbits + 63) / 64;
	int			form;

	if (len < 8 || (len & 7) || ((uintptr_t) blob & 7) || blob[0] != CC_BITS_MAGIC || get32(blob + 4) != nbits)
		CC_CORRUPT("bad bit vector header");
	form = blob[1];
	memset(words, 0, sizeof(uint64) * nw);
	switch (form)
	{
		case CCB_ZEROS:
			if (len != 8)
				CC_CORRUPT("bit vector length does not match");
			break;
		case CCB_ONES:
			if (len != 8)
				CC_CORRUPT("bit vector length does not match");
			sift_cc_set_ones(words, nbits);
			break;
		case CCB_RAW:
			if (len != 8 + CC_RUP8((nbits + 7) / 8))
				CC_CORRUPT("bit vector length does not match");
			memcpy(words, blob + 8, (nbits + 7) / 8);
			clear_tail(words, nbits);
			break;
		case CCB_SET:
		case CCB_CLEAR:
			{
							uint32		npos,
							nl;
				CcNode	   *nd;
				int64	   *pos;
				size_t		u;

				need(len, 16);
				npos = get32(blob + 8);
				nl = get32(blob + 12);
				if (npos > nbits || (nl & 7) || (uint64) nl + 16 != len)
					CC_CORRUPT("bit vector positions do not match");
				nd = parse_node(NULL, SIFT_CC_INT, blob + 16, nl, npos, 0, &u);
				if (u != nl)
					CC_CORRUPT("bit vector node does not match");
				pos = sift_alloc(sizeof(int64) * ((size_t) npos + SIFT_COL_PAD / 8));
				nd_i64(nd, pos);
				if (form == CCB_CLEAR)
					sift_cc_set_ones(words, nbits);
				for (uint32 i = 0; i < npos; i++)
				{
					if (pos[i] < 0 || pos[i] >= (int64) nbits || (i && pos[i] <= pos[i - 1]))
						CC_CORRUPT("bit vector position out of order");
					if (form == CCB_SET)
						words[pos[i] / 64] |= UINT64CONST(1) << (pos[i] % 64);
					else
						words[pos[i] / 64] &= ~(UINT64CONST(1) << (pos[i] % 64));
				}
				sift_free(pos);
				if (!sift_arena_scoped())
					cc_node_free(nd);
				break;
			}
		default:
			CC_CORRUPT("unknown bit vector form");
	}
}
