/*
 * bm25/posblk.c - the position stream of a term in blocks of SIFT_POS_EVERY postings (segment format 4; layout in bm25/posting/posting.h):
 * the block is a byte of the width of the largest first position and whether a posting has several, then a bit stream (least
 * significant bit first): a flag a posting for the several, the first positions at that width, the Rice parameter of the block
 * (4 bits), for each posting with several its occurrences less one in Elias gamma, then the low bits of all the gaps less one
 * and the quotients of them in unary. A posting is read alone: its first position is at a fixed place, the gaps of the ones
 * before it are skipped by counting the ends of unary codes. The writer and the merge hold the records of a posting as LEB128
 * varints (bm25/analyze/analyze.h), the reader turns a block back into them (sift_posblk_leb) for what copies records.
 */
#include "core/host.h"

#include "core/alloc_simd.h"
#include "core/varint.h"

#include "bm25/posting/posting.h"
#include "bm25/posting/int.h"

#define BLK_WIDTH_MASK	0x3f
#define BLK_MULTI		0x40
#define BLK_RAW			0x80
#define RICE_BITS		4
#define RICE_MAX		15

typedef struct BitWriter
{
	uint8	   *p;
	uint64		acc;
	int			n;				/* bits in acc, below 32 between calls */
} BitWriter;

/* nb <= 32 bits of v, low bits first */
static inline void
bw_put(BitWriter *w, uint64 v, int nb)
{
	w->acc |= v << w->n;
	w->n += nb;
	if (w->n >= 32)
	{
		memcpy(w->p, &w->acc, sizeof(uint32));
		w->p += sizeof(uint32);
		w->acc >>= 32;
		w->n -= 32;
	}
}

/* q zero bits and a one */
static inline void
bw_unary(BitWriter *w, uint32 q)
{
	for (; q >= 32; q -= 32)
		bw_put(w, 0, 32);
	bw_put(w, (uint64) 1 << q, q + 1);
}

/*
 * The Rice parameter of n gaps that add up to sum: the best of the three around the one their mean says, by the bits a geometric
 * distribution of that mean needs; *bits: the bits of all their codes, at most
 */
static int
rice_param(uint32 n, uint64 sum, uint64 *bits)
{
	int			lo = Min(Max(pg_leftmost_one_pos64(sum / n + 1) - 1, 0), RICE_MAX),
				best = lo;

	for (int kr = lo; kr <= Min(lo + 2, RICE_MAX); kr++)
	{
		uint64		b = (uint64) n * kr + (sum >> kr);

		if (kr == lo || b < *bits)
			*bits = b, best = kr;
	}
	*bits += n;
	return best;
}

void
sift_posbuf_grow(SiftPosBuf *out, uint32 n)
{
	const uint32 cap = Max(n, Max(64, out->cap * 2));

	sift_regrow_safe(out->mcxt, out->v, out->cap, cap, sizeof(uint32));
}

/* LEB128 at *pp, which the writer made */
static inline uint32
leb(const uint8 **pp)
{
	const uint8 *p = *pp;
	uint32		v = 0;
	int			s = 0;
	uint8		b;

	if (*p < 0x80)
	{
		*pp = p + 1;
		return *p;
	}
	do
	{
		b = *p++;
		v |= (uint32) (b & 0x7f) << s;
		s += 7;
	} while (b & 0x80);
	*pp = p;
	return v;
}

static void
sift_posbytes_grow(SiftPosBytes *b, Size need)
{
	Size		want;

	if (need <= b->cap)
		return;
	want = b->cap > SIZE_MAX / 2 ? SIZE_MAX : Max(need, Max((Size) 1024, b->cap * 2));
	/* check-memory: allow bounded by SIFT_BLOB_MAX or one decoded position block */
	b->data = b->data ? repalloc_huge(b->data, want) : MemoryContextAllocHuge(b->mcxt ? b->mcxt : CurrentMemoryContext, want);
	b->cap = want;
}

/* STOR[STOR-BM25-04]: posblk 32-doc max-pos bitwidth + 4B/32 ckpt (outlier pos inflates 31 docs; v7 PFOR-exc) */
/* Appends to out the block of the k postings whose records are at p (len bytes) */
void
sift_posblk_put(const uint8 *p, Size len, uint32 k, SiftPosBytes *out)
{
	const uint8 *raw = p;
	uint32		first[SIFT_POS_EVERY],
				cnt[SIFT_POS_EVERY],
				sbuf[512],
			   *gap = len <= lengthof(sbuf) ? sbuf : MemoryContextAllocHuge(CurrentMemoryContext, len * sizeof(uint32)),
				ngap = 0,
				maxfirst = 0,
				multi = 0,
				v;
	uint64		gsum = 0,
				bits,
				gbits = 0;
	int			wf,
				kr = 0;
	BitWriter	w = {0};

	for (uint32 i = 0; i < k; i++)
	{
		v = leb(&p);
		first[i] = v >> 1;
		maxfirst |= first[i];
		cnt[i] = 1;
		if (v & 1)
		{
			cnt[i] = leb(&p) + 2;
			multi |= 1U << i;
			for (uint32 j = 1; j < cnt[i]; j++)
			{
				v = leb(&p);
				gap[ngap++] = v;
				gsum += v;
			}
		}
	}
	wf = maxfirst ? pg_leftmost_one_pos32(maxfirst) + 1 : 0;
	bits = (uint64) k * wf;
	if (multi)
	{
		bits += k + RICE_BITS;
		kr = rice_param(ngap, gsum, &gbits);
		bits += gbits;
		for (uint32 i = 0; i < k; i++)
			if (multi >> i & 1)
				bits += 2 * pg_leftmost_one_pos32(cnt[i] - 1) + 1;
	}
	/* Bimodal / multi-field gaps can bloat Rice unary codes past raw LEB128: store raw records instead. */
	if ((bits + 7) / 8 > len)
	{
		sift_posbytes_grow(out, out->len + 1 + len);
		out->data[out->len++] = BLK_RAW;
		memcpy(out->data + out->len, raw, len);
		out->len += len;
		if (gap != sbuf)
			pfree(gap);
		return;
	}
	sift_posbytes_grow(out, out->len + 1 + bits / 8 + 8);
	w.p = out->data + out->len;
	*w.p++ = wf | (multi ? BLK_MULTI : 0);
	if (multi)
		bw_put(&w, multi, k);
	for (uint32 i = 0; i < k; i++)
		bw_put(&w, first[i], wf);
	if (multi)
	{
		bw_put(&w, kr, RICE_BITS);
		for (uint32 i = 0; i < k; i++)
		{
			uint32		nb;

			if (!(multi >> i & 1))
				continue;
			nb = pg_leftmost_one_pos32(cnt[i] - 1);
			bw_unary(&w, nb);
			bw_put(&w, (cnt[i] - 1) & ((1U << nb) - 1), nb);
		}
		for (uint32 j = 0; j < ngap; j++)
			bw_put(&w, gap[j] & (((uint32) 1 << kr) - 1), kr);
		for (uint32 j = 0; j < ngap; j++)
			bw_unary(&w, gap[j] >> kr);
	}
	for (; w.n > 0; w.n -= 8, w.acc >>= 8)
		*w.p++ = (uint8) w.acc;
	out->len = w.p - out->data;
	if (gap != sbuf)
		pfree(gap);
}

static inline uint64
ckpt_read_one(BufFile *f, bool fmt64)
{
	uint64		v64 = 0;
	uint32		v32 = 0;

	if (fmt64)
	{
		BufFileReadExact(f, &v64, sizeof(v64));
		return v64;
	}
	BufFileReadExact(f, &v32, sizeof(v32));
	return v32;
}

typedef struct FileBits
{
	BufFile *file;
	uint64 acc;
	int bits;
	uint32 used;
	uint64 flushed;
	uint8 bytes[BLCKSZ];
} FileBits;

static void
file_bits(FileBits *w, uint32 value, int n)
{
	w->acc |= (uint64) value << w->bits;
	w->bits += n;
	while (w->bits >= 8)
	{
		if (w->used == sizeof(w->bytes))
		{
			BufFileWrite(w->file, w->bytes, w->used);
			w->flushed += w->used;
			w->used = 0;
		}
		w->bytes[w->used] = (uint8) w->acc;
		w->used++;
		w->acc >>= 8;
		w->bits -= 8;
	}
}

static void
file_unary(FileBits *w, uint32 n)
{
	for (; n >= 32; n -= 32)
		file_bits(w, 0, 32);
	file_bits(w, 1U << n, n + 1);
}

static uint32
file_leb(BufFile *file)
{
	uint32 v = 0;

	for (int bits = 0;; bits += 7)
	{
		uint8 byte;

		BufFileReadExact(file, &byte, 1);
		SIFT_INVARIANT(bits < 35, "sift: invalid spooled position varint");
		v |= (uint32) (byte & 0x7f) << bits;
		if (!(byte & 0x80))
			return v;
	}
}

typedef struct PositionBlock
{
	uint32 first[SIFT_POS_EVERY];
	uint32 count[SIFT_POS_EVERY];
	uint32 gaps;
	uint32 multi;
	uint32 width;
	uint64 sum;
} PositionBlock;

static PositionBlock
read_block(BufFile *src, int k)
{
	PositionBlock block = {0};
	uint32 largest = 0;

	for (int i = 0; i < k; i++)
	{
		uint32 first = file_leb(src);
		uint32 gaps = (first & 1) ? file_leb(src) + 1 : 0;

		block.first[i] = first >> 1;
		block.count[i] = gaps;
		largest |= first >> 1;
		if (gaps)
			block.multi |= 1U << i;
		block.gaps += gaps;
		for (uint32 j = 0; j < gaps; j++)
		{
			block.sum += file_leb(src);
			if ((j & 8191) == 0)
				CHECK_FOR_INTERRUPTS();
		}
	}
	block.width = largest ? pg_leftmost_one_pos32(largest) + 1 : 0;
	return block;
}

static void
stream_gaps(BufFile *src, int k, FileBits *w, int kr, bool upper)
{
	for (int i = 0; i < k; i++)
	{
		uint32 first = file_leb(src);
		uint32 gaps = (first & 1) ? file_leb(src) + 1 : 0;

		for (uint32 j = 0; j < gaps; j++)
		{
			uint32 gap = file_leb(src);

			if (upper)
				file_unary(w, gap >> kr);
			else
				file_bits(w, gap & ((1U << kr) - 1), kr);
			if ((j & 8191) == 0)
				CHECK_FOR_INTERRUPTS();
		}
	}
}

static uint64
stream_block(BufFile *src, BufFile *dst, uint64 from, Size len, int k)
{
	PositionBlock b = read_block(src, k);
	uint64 bits = (uint64) k * b.width, gbits = 0;
	int kr = 0;
	uint8 header;
	FileBits w = {.file = dst};

	if (b.multi)
	{
		kr = rice_param(b.gaps, b.sum, &gbits);
		bits += k + RICE_BITS + gbits;
		for (int i = 0; i < k; i++)
			if (b.count[i])
				bits += 2 * pg_leftmost_one_pos32(b.count[i]) + 1;
	}
	if ((bits + 7) / 8 > len)
	{
		SIFT_INVARIANT(BufFileSeek(src, 0, from, SEEK_SET) == 0, "sift: could not rewind the raw position block");
		BufFileWrite(dst, &(uint8) {BLK_RAW}, 1);
		for (Size left = len; left > 0;)
		{
			int take = Min(left, sizeof(w.bytes));

			CHECK_FOR_INTERRUPTS();
			BufFileReadExact(src, w.bytes, take);
			BufFileWrite(dst, w.bytes, take);
			left -= take;
		}
		return len + 1;
	}
	header = b.width | (b.multi ? BLK_MULTI : 0);
	BufFileWrite(dst, &header, 1);
	if (b.multi)
		file_bits(&w, b.multi, k);
	for (int i = 0; i < k; i++)
		file_bits(&w, b.first[i], b.width);
	if (b.multi)
	{
		file_bits(&w, kr, RICE_BITS);
		for (int i = 0; i < k; i++)
			if (b.count[i])
			{
				int nb = pg_leftmost_one_pos32(b.count[i]);

				file_unary(&w, nb);
				file_bits(&w, b.count[i] & ((1U << nb) - 1), nb);
			}
		if (kr)
		{
			SIFT_INVARIANT(BufFileSeek(src, 0, from, SEEK_SET) == 0, "sift: could not rewind position gaps");
			stream_gaps(src, k, &w, kr, false);
		}
		SIFT_INVARIANT(BufFileSeek(src, 0, from, SEEK_SET) == 0, "sift: could not rewind position gaps");
		stream_gaps(src, k, &w, kr, true);
	}
	if (w.bits)
		file_bits(&w, 0, 8 - w.bits);
	BufFileWrite(dst, w.bytes, w.used);
	return 1 + w.flushed + w.used;
}

Size
sift_posblk_spool(BufFile **records, BufFile **checkpoints, uint64 n, Size rawlen, bool fmt64, MemoryContext mcxt)
{
	uint64 nck = (n + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY;
	uint64 from, size = 0;
	BufFile *blocks = BufFileCreateTemp(false), *ckpt = BufFileCreateTemp(false);
	uint8 raw[BLCKSZ];
	SiftPosBytes out = {.mcxt = mcxt};

	SIFT_INVARIANT(BufFileSeek(*checkpoints, 0, 0, SEEK_SET) == 0 && BufFileSeek(*records, 0, 0, SEEK_SET) == 0,
				   "sift: could not rewind build position blocks");
	from = ckpt_read_one(*checkpoints, fmt64);
	SIFT_INVARIANT(from == 0, "sift: invalid initial position checkpoint");
	for (uint64 i = 0; i < nck; i++)
	{
		uint64 to = i + 1 < nck ? ckpt_read_one(*checkpoints, fmt64) : rawlen;
		uint64 len = to - from;
		uint32 k = Min(SIFT_POS_EVERY, n - i * SIFT_POS_EVERY);

		CHECK_FOR_INTERRUPTS();
		if (fmt64)
			BufFileWrite(ckpt, &size, sizeof(size));
		else
			BufFileWrite(ckpt, &(uint32) {(uint32) size}, sizeof(uint32));
		if (len > sizeof(raw))
			size += stream_block(*records, blocks, from, len, k);
		else
		{
			BufFileReadExact(*records, raw, len);
			out.len = 0;
			sift_posblk_put(raw, len, k, &out);
			BufFileWrite(blocks, out.data, out.len);
			size += out.len;
		}
		from = to;
	}
	BufFileClose(*records);
	BufFileClose(*checkpoints);
	*records = blocks;
	*checkpoints = ckpt;
	if (out.data)
		pfree(out.data);
	return size;
}

/* Bits of a block: nb <= 56 at bit bp (the 8 bytes from the byte of bp are readable) */
static inline uint64
br_get(const uint8 *b, uint64 bp, int nb)
{
	uint64		x;

	memcpy(&x, b + (bp >> 3), sizeof(x));
	return (x >> (bp & 7)) & (((uint64) 1 << nb) - 1);
}

/* The number of zero bits before the next one, which is consumed too; false when the block ends first */
static inline bool
br_unary(const uint8 *b, uint64 *bp, uint64 nbits, uint32 *q)
{
	uint64		x;

	for (uint64 n = 0;;)
	{
		if (*bp >= nbits)
			return false;
		memcpy(&x, b + (*bp >> 3), sizeof(x));
		x >>= *bp & 7;
		if (x)
		{
			uint32		z = pg_rightmost_one_pos64(x);

			*bp += z + 1;
			n += z;
			*q = n;
			return *bp <= nbits && n <= PG_UINT32_MAX;
		}
		n += 56;
		*bp += 56;
	}
}

/* Opens the block of the k postings (len bytes, 8 more readable behind it); false when it is malformed */
bool
sift_posblk_open(SiftPosBlk *bk, const uint8 *b, uint32 len, uint32 k)
{
	uint64		nbits = (uint64) len * 8,
				bp = 8,
				gaps = 0;
	uint32		multi = 0;

	if (len < 1)
		return false;
	if (b[0] & BLK_RAW)
	{
		const uint8 *q = b + 1,
				   *end = b + len;

		if (b[0] != BLK_RAW)
			return false;
		bk->b = b;
		bk->nbits = nbits;
		bk->k = k;
		bk->wf = 0;
		bk->multi = 0;
		bk->uck_valid = 0;
		for (uint32 i = 0; i < k; i++)
		{
			uint32		v,
						cnt = 1;

			bk->gofs[i] = (uint64) (q - b);
			if (!get_v32(&q, end, &v))
				return false;
			if (v & 1)
			{
				if (!get_v32(&q, end, &v) || (uint64) v + 1 > (uint64) (end - q))
					return false;
				cnt = v + 2;
				for (uint32 j = 1; j < cnt; j++)
					if (!get_v32(&q, end, &v))
						return false;
			}
			bk->cnt[i] = cnt;
		}
		bk->gofs[k] = (uint64) (q - b);
		bk->end_bp = nbits;
		return q == end;
	}
	if ((bk->wf = b[0] & BLK_WIDTH_MASK) > 32)
		return false;
	bk->b = b;
	bk->nbits = nbits;
	bk->k = k;
	bk->uck_valid = 0;
	if (b[0] & BLK_MULTI)
	{
		multi = br_get(b, bp, k);
		bp += k;
	}
	bk->multi = multi;
	bk->first_bp = bp;
	bp += (uint64) k * bk->wf;
	bk->end_bp = bp;
	if (bp > nbits || ((b[0] & BLK_MULTI) != 0) != (multi != 0))
		return false;
	if (multi)
	{
		if (bp + RICE_BITS > nbits)
			return false;
		bk->kr = br_get(b, bp, RICE_BITS);
		bp += RICE_BITS;
		for (uint32 i = 0; i < k; i++)
		{
			uint32		nb,
						x;

			bk->gofs[i] = gaps;
			bk->cnt[i] = 1;
			if (!(multi >> i & 1))
				continue;
			if (!br_unary(b, &bp, nbits, &nb) || nb > 31)
				return false;
			x = (1U << nb) | br_get(b, bp, nb);
			bp += nb;
			if (bp > nbits || x > nbits || x == UINT32_MAX)
				return false;
			bk->cnt[i] = x + 1;
			gaps += x;
		}
		bk->gofs[k] = gaps;
		bk->rb = bp;
		bk->ub = bk->upos = bp + gaps * bk->kr;
		bk->ug = 0;
		if (bk->ub + gaps > nbits)
			return false;
	}
	else
	{
		for (uint32 i = 0; i < k; i++)
			bk->cnt[i] = 1;
		memset(bk->gofs, 0, sizeof(bk->gofs));
	}
	return true;
}

/* Moves the scan of the unary codes to the start of the code of gap g */
static bool
unary_seek(SiftPosBlk *bk, uint64 g)
{
	uint64		skip;

	if (g < bk->ug)
	{
		bk->upos = bk->ub, bk->ug = 0;
		for (int c = 3; c >= 0; c--)
			if ((bk->uck_valid >> c & 1) && bk->uck_g[c] <= g)
			{
				bk->upos = bk->uck_pos[c], bk->ug = bk->uck_g[c];
				break;
			}
	}
	skip = g - bk->ug;
	bk->ug = g;
	while (skip > 0)
	{
		uint64		x;
		uint32		sh,
					c;

		if (bk->upos >= bk->nbits)
			return false;
		memcpy(&x, bk->b + (bk->upos >> 3), sizeof(x));
		sh = bk->upos & 7;
		x >>= sh;
		c = pg_popcount64(x);
		if (c < skip)
		{
			skip -= c;
			bk->upos += 64 - sh;
			continue;
		}
		for (; skip > 1; skip--)
			x &= x - 1;
		bk->upos += pg_rightmost_one_pos64(x) + 1;
		skip = 0;
	}
	return bk->upos <= bk->nbits;
}

/* The next gap less one of the posting being read, whose low bits are at *rbp; false when the block ends first */
static inline bool
next_gap(SiftPosBlk *bk, uint64 *rbp, uint32 *g)
{
	uint64		x;
	uint32		q;

	memcpy(&x, bk->b + (bk->upos >> 3), sizeof(x));
	x >>= bk->upos & 7;
	if (x)
	{
		q = pg_rightmost_one_pos64(x);
		bk->upos += q + 1;
	}
	else if (!br_unary(bk->b, &bk->upos, bk->nbits, &q))
		return false;
	*g = (q << bk->kr) | (uint32) br_get(bk->b, *rbp, bk->kr);
	*rbp += bk->kr;
	return bk->upos <= bk->nbits;
}

/* The occurrences of posting i of the block into v (SiftPosBlk.cnt[i] of them); false when the block is malformed */
bool
sift_posblk_get(SiftPosBlk *bk, uint32 i, uint32 *v)
{
	uint32		n = bk->cnt[i],
				pos;
	uint64		rbp;

	if (bk->b[0] & BLK_RAW)
	{
		const uint8 *q = bk->b + bk->gofs[i];

		pos = leb(&q) >> 1;
		*v = pos;
		if (n > 1)
		{
			(void) leb(&q);
			for (uint32 j = 1; j < n; j++)
				v[j] = pos += leb(&q) + 1;
		}
		return true;
	}
	pos = br_get(bk->b, bk->first_bp + (uint64) i * bk->wf, bk->wf);

	*v = pos;
	if (n == 1)
		return true;
	if (!unary_seek(bk, bk->gofs[i]))
		return false;
	if ((i & 7) == 0)
	{
		bk->uck_g[i >> 3] = bk->ug;
		bk->uck_pos[i >> 3] = bk->upos;
		bk->uck_valid |= 1 << (i >> 3);
	}
	rbp = bk->rb + (uint64) bk->gofs[i] * bk->kr;
	for (uint32 j = 1; j < n; j++)
	{
		uint32		g;

		if (!next_gap(bk, &rbp, &g))
			return false;
		pos += g + 1;
		v[j] = pos;
	}
	bk->ug += n - 1;
	return true;
}

/*
 * Appends to out the records of the k postings of the block (len bytes, 8 more readable behind it) as the writer takes them, lend[i]
 * being where the one of posting i ends in out; false when the block is not exactly what sift_posblk_put makes
 */
bool
sift_posblk_leb(const uint8 *b, uint32 len, uint32 k, SiftPosBytes *out, Size *lend)
{
	SiftPosBlk	bk;
	uint8	   *p;
	uint64		rbp;

	if (!sift_posblk_open(&bk, b, len, k))
		return false;
	if (b[0] & BLK_RAW)
	{
		Size		base = out->len,
					rawlen = len - 1;

		sift_posbytes_grow(out, base + rawlen);
		memcpy(out->data + base, b + 1, rawlen);
		for (uint32 i = 0; i < k; i++)
			lend[i] = base + (Size) (bk.gofs[i + 1] - 1);
		out->len = base + rawlen;
		return true;
	}
	sift_posbytes_grow(out, out->len + (Size) 5 * (2 * (Size) k + bk.gofs[k]) + 8);
	p = out->data + out->len;
	rbp = bk.rb;
	for (uint32 i = 0; i < k; i++)
	{
		uint32		n = bk.cnt[i];
		uint64		v = br_get(b, bk.first_bp + (uint64) i * bk.wf, bk.wf) << 1 | (n > 1);

		if (v < 0x80)
			*p++ = (uint8) v;
		else
			p = sift_put_varint(p, v);
		if (n > 1)
		{
			p = sift_put_varint(p, n - 2);
			for (uint32 j = 1; j < n; j++)
			{
				uint32		g;

				if (!next_gap(&bk, &rbp, &g))
					return false;
				if (g < 0x80)
					*p++ = (uint8) g;
				else
					p = sift_put_varint(p, g);
			}
		}
		lend[i] = p - out->data;
	}
	out->len = p - out->data;
	return (((bk.multi ? bk.upos : bk.end_bp) + 7) / 8) == len;
}
