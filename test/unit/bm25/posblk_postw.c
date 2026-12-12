/*
 * test/unit/bm25/posblk_postw.c - bimodal/multi-field gap fallback in bm25/posblk.c
 * and dense-SB geometric growth + poslen spool budget in bm25/postw/, and a staged term written as in memory, LIST or GROUPED.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

static int	repalloc_huge_calls;

static void *
count_repalloc_huge(void *p, Size n)
{
	repalloc_huge_calls++;
	return repalloc_huge(p, n);
}

#define repalloc_huge count_repalloc_huge
#include "bm25/posblk.c"
#include "bm25/postw/postw.c"
#include "bm25/postw/spool.c"
#undef repalloc_huge

static uint64 sw_bytes;
static uint8 *sw_buf;
static uint64 sw_cap;

static uint8 *
sw_room(size_t len)
{
	if (sw_buf == NULL || sw_bytes + len > sw_cap)
	{
		sw_cap = Max(Max(2 * sw_cap, sw_bytes + len), 4096);
		sw_buf = sw_buf ? repalloc(sw_buf, sw_cap) : palloc(sw_cap);
	}
	sw_bytes += len;
	return sw_buf + sw_bytes - len;
}

void
sift_sw_write(SiftStreamWriter *sw, const void *data, size_t len)
{
	memcpy(sw_room(len), data, len);
}

uint64
sift_sw_tell(const SiftStreamWriter *sw)
{
	return sw_bytes;
}

void
sift_sw_write_file(SiftStreamWriter *sw, BufFile *file, uint64 len)
{
	memset(sw_room(len), 0, len);
}

void
sift_sw_write_spool(SiftStreamWriter *sw, SiftSpool *sp)
{
	uint64		len = sift_spool_len(sp);

	sift_spool_rewind(sp);
	sift_spool_read(sp, sw_room(len), len);
	sift_spool_close(sp);
}

void
sift_sw_write_spool32(SiftStreamWriter *sw, SiftSpool *sp)
{
	uint64		v;

	sift_spool_rewind(sp);
	for (uint64 left = sift_spool_len(sp) / sizeof(v); left > 0; left--)
	{
		sift_spool_read(sp, &v, sizeof(v));
		memcpy(sw_room(sizeof(uint32)), &(uint32) {(uint32) v}, sizeof(uint32));
	}
	sift_spool_close(sp);
}

uint8
sift_kern_bound_u8(const SiftBm25 *ref, uint32 tf, uint32 dl)
{
	return 1;
}

void
sift_kern_tf_encode(uint8 *l1, uint8 *nib, uint8 *esc, SiftTfPos *pos, const uint8 *tf, uint32 n)
{
	pos->rank += n;
}

/* Build LEB128 record for one posting with positions[0..cnt-1] */
static uint8 *
encode_posting(uint8 *p, const uint32 *pos, uint32 cnt)
{
	p = sift_put_varint(p, ((uint64) pos[0] << 1) | (cnt > 1));
	if (cnt > 1)
	{
		p = sift_put_varint(p, cnt - 2);
		for (uint32 j = 1; j < cnt; j++)
			p = sift_put_varint(p, pos[j] - pos[j - 1] - 1);
	}
	return p;
}

static void
verify_roundtrip(const uint8 *rec, Size rec_len, uint32 k, const uint32 *exp_pos, const uint32 *exp_off,
				 const uint32 *exp_cnt, bool expect_compact_raw, const char *label)
{
	SiftPosBytes blk = {.mcxt = CurrentMemoryContext};
	SiftPosBytes back = {.mcxt = CurrentMemoryContext};
	Size		lend[SIFT_POS_EVERY];
	uint8	   *buf;
	SiftPosBlk	bk;

	sift_posblk_put(rec, rec_len, k, &blk);
	if (expect_compact_raw)
		SIFT_CHECKF(blk.len <= 1 + rec_len, "%s: encoded %zu bytes exceeds raw fallback bound %zu",
					label, (size_t) blk.len, (size_t) (1 + rec_len));
	else
		SIFT_CHECKF(blk.len < rec_len, "%s: uniform block %zu bytes did not compress below %zu",
					label, (size_t) blk.len, (size_t) rec_len);

	buf = palloc0(blk.len + 8);
	memcpy(buf, blk.data, blk.len);
	SIFT_CHECKF(sift_posblk_open(&bk, buf, (uint32) blk.len, k), "%s: sift_posblk_open failed", label);
	for (uint32 step = 0; step < 2 * k; step++)
	{
		uint32		i = (step * 7 + 3) % k;
		uint32	   *v = palloc(sizeof(uint32) * Max(bk.cnt[i], 1));

		SIFT_CHECKF(bk.cnt[i] == exp_cnt[i], "%s: posting %u cnt %u != %u", label, i, bk.cnt[i], exp_cnt[i]);
		SIFT_CHECKF(sift_posblk_get(&bk, i, v), "%s: posting %u get failed", label, i);
		SIFT_CHECKF(memcmp(v, exp_pos + exp_off[i], sizeof(uint32) * exp_cnt[i]) == 0,
					"%s: posting %u decoded positions mismatch", label, i);
		pfree(v);
	}
	SIFT_CHECKF(sift_posblk_leb(buf, (uint32) blk.len, k, &back, lend), "%s: sift_posblk_leb failed", label);
	SIFT_CHECKF(back.len == rec_len && memcmp(back.data, rec, rec_len) == 0 && lend[k - 1] == rec_len,
				"%s: leb roundtrip mismatch (len %zu vs %zu)", label, (size_t) back.len, (size_t) rec_len);
	SIFT_CHECK(sift_posblk_open(&bk, buf, (uint32) blk.len, k));
	for (uint32 i = 1; i < k; i += 2)
	{
		back.len = 0;
		SIFT_CHECKF(sift_posblk_record(&bk, i, &back), "%s: record %u is unreadable", label, i);
		SIFT_CHECKF(back.len == lend[i] - lend[i - 1] && memcmp(back.data, rec + lend[i - 1], back.len) == 0,
					"%s: record %u differs after skipping a posting", label, i);
	}

	/* Truncated / corrupt header must fail cleanly */
	back.len = 0;
	SIFT_CHECKF(!sift_posblk_leb(buf, (uint32) blk.len - 1, k, &back, lend), "%s: truncated block accepted", label);
	if (blk.len > 1)
	{
		buf[0] |= 0x80 | 0x01;
		SIFT_CHECKF(!sift_posblk_open(&bk, buf, (uint32) blk.len, k), "%s: corrupt raw header accepted", label);
	}
	pfree(buf);
	pfree(blk.data);
	pfree(back.data);
}

static void
check_posblk_bimodal(void)
{
	/* Case 1: k = 1, 64 tiny gaps of 0 + 1 multi-field gap of 5,000,000 */
	{
		uint32		pos[66];
		uint32		off[2] = {0, 66};
		uint32		cnt[1] = {66};
		uint8		rec[256];
		uint8	   *p;

		for (uint32 i = 0; i < 65; i++)
			pos[i] = i;
		pos[65] = 65 + 5000000;
		p = encode_posting(rec, pos, 66);
		verify_roundtrip(rec, (Size) (p - rec), 1, pos, off, cnt, true, "bimodal_k1_5M");
	}

	/* Case 2: k = 32, multi-field docs with 32 tiny gaps + 196,608 (3 * SIFT_FIELD_GAP) gap */
	{
		uint32		pos[32 * 34];
		uint32		off[33];
		uint32		cnt[32];
		uint8		rec[4096];
		uint8	   *p = rec;
		uint32		total = 0;

		for (uint32 i = 0; i < 32; i++)
		{
			off[i] = total;
			cnt[i] = 34;
			for (uint32 j = 0; j < 33; j++)
				pos[total + j] = i * 5 + j;
			pos[total + 33] = pos[total + 32] + 3 * 65536 + 1;
			p = encode_posting(p, pos + total, 34);
			total += 34;
		}
		off[32] = total;
		verify_roundtrip(rec, (Size) (p - rec), 32, pos, off, cnt, true, "bimodal_k32_multifield");
	}

	/* Case 3: uniform tight gaps still use Rice and compress below raw LEB128 */
	{
		uint32		pos[32 * 20];
		uint32		off[33];
		uint32		cnt[32];
		uint8		rec[2048];
		uint8	   *p = rec;
		uint32		total = 0;

		for (uint32 i = 0; i < 32; i++)
		{
			off[i] = total;
			cnt[i] = 20;
			for (uint32 j = 0; j < 20; j++)
				pos[total + j] = i + j * 2;
			p = encode_posting(p, pos + total, 20);
			total += 20;
		}
		off[32] = total;
		verify_roundtrip(rec, (Size) (p - rec), 32, pos, off, cnt, false, "uniform_k32_rice");
	}
}

static void
check_postw_dense_sb_and_poslen(void)
{
	SiftScoreRef ref = {.k1 = 1.2f, .b = 0.75f, .avgdl = 100.0f};
	SiftTermInfo info;
	SiftKey		keys[64];
	uint8		tf[64];
	uint16		dl[64];

	for (int i = 0; i < 64; i++)
	{
		tf[i] = 1;
		dl[i] = 100;
	}

	/* Subtest 1: below spool_limit across SBs respects spool_limit without doubling past it */
	{
		SiftPostingWriter *w = sift_postw_begin((SiftStreamWriter *) 1, &ref, CurrentMemoryContext);

		w->grouped_min = 1000;
		sift_postw_spool(w, 2000 * SIFT_POSTW_BYTES);
		for (uint32 i = 0; i < 1900; i += 64)
		{
			int			n = (int) Min(64, 1900 - i);

			for (int j = 0; j < n; j++)
			{
				uint32		sb = (i + j) / 1000;
				uint32		off = (i + j) % 1000 + 1;

				keys[j] = (((uint64) sb << SIFT_SB_SHIFT) << 16) | off;
			}
			sift_postw_add(w, keys, tf, dl, n, NULL, NULL);
		}
		SIFT_CHECKF(w->sp == NULL, "writer staged below spool_limit");
		SIFT_CHECKF(w->cap == 2000, "below spool_limit cap %u != 2000 (overshot spool_limit)", w->cap);
		sift_postw_end_term(w, &info);
	}

	/* Subtest 2: dense single SB past spool_limit grows geometrically (not quadratic per-batch realloc) */
	{
		SiftPostingWriter *w = sift_postw_begin((SiftStreamWriter *) 1, &ref, CurrentMemoryContext);

		w->grouped_min = 1000;
		sift_postw_spool(w, 2000 * SIFT_POSTW_BYTES);
		repalloc_huge_calls = 0;
		for (uint32 i = 0; i < 20000; i += 64)
		{
			int			n = (int) Min(64, 20000 - i);

			for (int j = 0; j < n; j++)
			{
				uint32		pg = (i + j) / 100;
				uint32		off = (i + j) % 100 + 1;

				keys[j] = ((uint64) pg << 16) | off;
			}
			sift_postw_add(w, keys, tf, dl, n, NULL, NULL);
		}
		/* 4 arrays (keys, tf, bound, ckpt) x <= 6 geometric doublings = <= 24 repalloc_huge calls */
		SIFT_CHECKF(repalloc_huge_calls <= 32,
					"dense-SB past spool_limit triggered %d repalloc_huge calls (quadratic clamp)", repalloc_huge_calls);
		sift_postw_end_term(w, &info);
		SIFT_CHECKF(info.df == 20000, "dense-SB df %u != 20000", info.df);
	}

	/* Subtest 3: few postings (< spool_limit) with large poslen triggers spooling on poslen budget */
	{
		SiftPostingWriter *w = sift_postw_begin((SiftStreamWriter *) 1, &ref, CurrentMemoryContext);
		uint8		rec[1024];
		uint32		plen[1];
		uint8	   *p = rec;

		/* Valid LEB128 position record of ~1000 bytes (first=0, 1000 gaps of 0) */
		p = sift_put_varint(p, 1);
		p = sift_put_varint(p, 999);
		memset(p, 0, 1000);
		plen[0] = (uint32) ((p - rec) + 1000);

		w->grouped_min = 8192;
		sift_postw_spool(w, 8192);
		sift_postw_posblk(w);
		for (uint32 i = 0; i < 200; i++)
		{
			uint32		sb = i / 100;
			uint32		off = i % 100 + 1;

			keys[0] = (((uint64) sb << SIFT_SB_SHIFT) << 16) | off;
			sift_postw_add(w, keys, tf, dl, 1, rec, plen);
		}
		SIFT_CHECKF(w->sp != NULL, "large poslen (%zu bytes) with df=200 did not trigger spool", (size_t) w->poslen);
		SIFT_CHECKF(w->pos == NULL && w->poscap == 0, "spooled writer kept in-memory pos buffer (%zu bytes)", (size_t) w->poscap);
		sift_postw_end_term(w, &info);
		SIFT_CHECKF(info.df == 200 && (info.flags & SIFT_TERM_POS2), "spooled poslen term metadata mismatch");
	}
}

/* The keys of a term: a few blocks of each superblock, one block of each superblock, or consecutive blocks full of postings */
typedef enum TermKeys
{
	KEYS_DENSE,
	KEYS_SPARSE,
	KEYS_CONTIGUOUS,
} TermKeys;

static SiftKey
term_key(TermKeys spread, uint32 i)
{
	if (spread == KEYS_SPARSE)
		return (((uint64) i * 3) << SIFT_SB_SHIFT) << 16 | 1;
	if (spread == KEYS_CONTIGUOUS)
		return ((uint64) (i / 200) << 16) | (i % 200 + 1);
	return (((uint64) (i / 700) << SIFT_SB_SHIFT) << 16) | ((uint64) (i % 700 / 7 * 2) << 16) | (i % 7 * 37 + 1);
}

/* The blob of a term of n postings with positions, staged from spool_postings on (0: never), and its info */
static uint8 *
postw_term_blob(TermKeys spread, uint32 n, uint32 spool_postings, SiftTermInfo *info, bool *staged)
{
	SiftScoreRef ref = {.k1 = 1.2f,.b = 0.75f,.avgdl = 100.0f};
	SiftPostingWriter *w = sift_postw_begin((SiftStreamWriter *) 1, &ref, CurrentMemoryContext);
	uint8	   *blob;

	w->grouped_min = 8192;
	if (spool_postings)
		sift_postw_spool(w, (Size) spool_postings * SIFT_POSTW_BYTES);
	sift_postw_posblk(w);
	*staged = false;
	for (uint32 i = 0; i < n; i++)
	{
		SiftKey		key = term_key(spread, i);
		uint8		tf = 1;
		uint16		dl = 100;
		uint32		pos = i % 50,
					plen;
		uint8		rec[16];

		plen = (uint32) (encode_posting(rec, &pos, 1) - rec);
		sift_postw_add(w, &key, &tf, &dl, 1, rec, &plen);
		*staged |= w->sp != NULL;
	}
	sw_bytes = 0;
	sift_postw_end_term(w, info);
	blob = palloc(info->post_len);
	memcpy(blob, sw_buf + info->post_off, info->post_len);
	return blob;
}

/* A term staged below grouped_min is the LIST blob the writer makes of it in memory, byte for byte */
static void
check_staged_matches_memory(void)
{
	const uint32 ns[] = {300, 6000, 8191, 8192, 8193, 20000};
	bool		kinds[2] = {false, false};

	for (TermKeys spread = KEYS_DENSE; spread <= KEYS_CONTIGUOUS; spread++)
		for (uint32 c = 0; c < lengthof(ns); c++)
		{
			uint32		n = ns[c];
			SiftTermInfo mem,
						staged;
			bool		was_staged;
			uint8	   *a = postw_term_blob(spread, n, 0, &mem, &was_staged);
			uint8	   *b = postw_term_blob(spread, n, 100, &staged, &was_staged);

			SIFT_CHECKF(was_staged, "keys %d n %u: the term was not staged", spread, n);
			SIFT_CHECKF(n >= 8192 || (mem.flags & SIFT_TERM_SPARSE), "keys %d n %u: the term in memory is not LIST", spread, n);
			if (n >= 8192)
				kinds[(mem.flags & SIFT_TERM_SPARSE) != 0] = true;
			SIFT_CHECKF(staged.flags == mem.flags && staged.df == mem.df && staged.post_len == mem.post_len &&
						staged.codec_len == mem.codec_len && staged.pos_len == mem.pos_len && staged.max_bound == mem.max_bound,
						"keys %d n %u: staged info differs (flags %x/%x, len %u/%u, codec %u/%u)", spread, n, staged.flags,
						mem.flags, (uint32) staged.post_len, (uint32) mem.post_len, (uint32) staged.codec_len, (uint32) mem.codec_len);
			SIFT_CHECKF(memcmp(a, b, Min(staged.post_len, mem.post_len)) == 0, "keys %d n %u: staged blob differs", spread, n);
			pfree(a);
			pfree(b);
		}
	SIFT_CHECKF(kinds[0] && kinds[1], "the terms of grouped_min postings or more are not both GROUPED and LIST");
}

int
main(void)
{
	check_posblk_bimodal();
	check_postw_dense_sb_and_poslen();
	check_staged_matches_memory();
	return sift_check_summary();
}
