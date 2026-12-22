/*
 * col/granule_vec.c - a range of rows of a chunk decoded straight into the native vector of the aggregation engine (agg/vec.h), and the layout of the lengths of an array column.
 */
#include "core/host.h"
#include "core/cpu.h"
#include "core/simd_isa.h"

#include "agg/vexpr/str.h"
#include "col/granule/int.h"
#include "core/cmp.h"
#include "core/damage.h"
#include "core/popcount.h"

/* The 8 bytes at byte at of a bitmap of nbytes bytes, those past its end zero */
static inline uint64
load_word(const uint8 *bits, uint32 nbytes, uint32 at)
{
	uint64		w = 0;

	if (at < nbytes)
		memcpy(&w, bits + at, Min(8, nbytes - at));
	return w;
}

/* Bits [from, from + n) of a bitmap of nbytes bytes as words of a vector (bit i of the result is bit from + i; the bits past n are zero), a word at a time */
static void
bits_slice(const uint8 *bits, uint32 nbytes, int from, int n, uint64 *words)
{
	memset(words, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int w = 0; w * 64 < n; w++)
	{
		uint32		bit = from + 64 * w,
					sh = bit & 7;
		uint64		lo = load_word(bits, nbytes, bit >> 3),
					v = sh == 0 ? lo : (lo >> sh) | (load_word(bits, nbytes, (bit >> 3) + 8) << (64 - sh));

		words[w] = v;
	}
	if (n & 63)
		words[n >> 6] &= (UINT64CONST(1) << (n & 63)) - 1;
}

/* The validity of rows [from, from + n) of a chunk as the words of a vector */
static void
validity_slice(const SiftChunk *c, int from, int n, uint64 *words)
{
	if (c->ref->flags & SIFT_CHUNK_ALL_NULL)
		memset(words, 0, SIFT_VEC_WORDS * sizeof(uint64));
	else if (c->validity == NULL)
	{
		memset(words, 0, SIFT_VEC_WORDS * sizeof(uint64));
		memset(words, 0xFF, (size_t) (n >> 6) * 8);
		if (n & 63)
			words[n >> 6] = (UINT64CONST(1) << (n & 63)) - 1;
	}
	else
		bits_slice(c->validity, (c->nrows + 7) >> 3, from, n, words);
}

static inline bool
word_bit(const uint64 *words, int i)
{
	return (words[i >> 6] >> (i & 63)) & 1;
}

static void
want(const SiftChunk *c, bool ok)
{
	if (!ok)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift: chunk encoding %u cannot be decoded to the vector type asked for", c->enc),
					errhint("The part was written by another pg_sift release: REINDEX the index.")));
}

static bool
is_int_enc(int enc)
{
	return enc == SIFT_CENC_INT_FOR || enc == SIFT_CENC_INT_DELTA || enc == SIFT_CENC_INT_CONST || enc == SIFT_CENC_RLE || enc == SIFT_CENC_NUM64 || enc == SIFT_CENC_BOOL_BITS ||
		enc == SIFT_CENC_LIST_LEN || enc == SIFT_CENC_KEY_PRESENT || enc == SIFT_CENC_ALL_NULL;
}

static bool
is_f8_enc(int enc)
{
	return enc == SIFT_CENC_FLOAT_RAW || enc == SIFT_CENC_ALP || enc == SIFT_CENC_FLOAT_BSS || enc == SIFT_CENC_ALP_RD || enc == SIFT_CENC_ALL_NULL;
}

static bool
is_str_enc(int enc)
{
	return enc == SIFT_CENC_STR_INLINE || enc == SIFT_CENC_STR_BLOCK || enc == SIFT_CENC_STR_FSST || enc == SIFT_CENC_DICT_CODE || enc == SIFT_CENC_STR_VIEW || enc == SIFT_CENC_UUID16 ||
		enc == SIFT_CENC_NUM128 || enc == SIFT_CENC_INTERVAL16 || enc == SIFT_CENC_FIXED16 || enc == SIFT_CENC_STR_PROMO || enc == SIFT_CENC_ALL_NULL;
}

static uint64
load_be64(const char *p)
{
	uint64		v;

	memcpy(&v, p, 8);
	return __builtin_bswap64(v);
}


static void
free_if(void *p)
{
	if (p != NULL)
		pfree(p);
}

static void
cursor_bad_rows(const SiftGranVecCursor *cur, int col_row_off, int nrows)
{
	ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: rows [%d, %d) of column %d are not in the granule", col_row_off, col_row_off + nrows, cur->chunk.idx - 1)));
}

void
sift_vec_cursor_open(const SiftGranuleView *v, int col, SiftVecType vtype, SiftGranVecCursor *cur)
{
	*cur = (SiftGranVecCursor) {.vtype = vtype,.cx = CurrentMemoryContext};
	if (col < 0 || col + 1 >= v->hdr->nchunks)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: column %d is not in the granule", col)));
	sift_chunk_open(v, col + 1, &cur->chunk);
	cur->open = true;
}

void
sift_vec_cursor_close(SiftGranVecCursor *cur)
{
	if (cur->cc != NULL)
		sift_cc_close(cur->cc);
	if (cur->dict_ready && !cur->dict.part)
	{
		free_if((void *) cur->dict.off);
		free_if((void *) cur->dict.bytes);
	}
	free_if(cur->dict_codes);
	free_if(cur->alp_all);
	free_if(cur->str_p);
	free_if(cur->str_len);
	sift_str_own_free(&cur->str_own);
	free_if(cur->exc);
	free_if(cur->exc_mask_own);
	free_if(cur->num);
	free_if(cur->batch_p);
	free_if(cur->batch_len);
	if (cur->open)
		sift_chunk_close(&cur->chunk);
	*cur = (SiftGranVecCursor) {0};
}

/* The exceptions of the chunk as the stream the aggregation reads, made once for the granule */
static const SiftVariantExcStream *
cursor_exc(SiftGranVecCursor *cur)
{
	const SiftChunk *c = &cur->chunk;
	SiftVariantExcStream *x;

	if (cur->exc != NULL || c->exc == NULL || !(c->ref->flags & SIFT_CHUNK_HAS_OVERFLOW))
		return cur->exc;
	x = palloc0(sizeof(SiftVariantExcStream));
	x->n_entries = c->exc->n_entries;
	x->payload_bytes = c->exc->payload_bytes;
	x->exc_mask = sift_chunk_exc_mask(c);
	if (!(c->exc->flags & SIFT_EXC_MASKED))
		cur->exc_mask_own = (uint64 *) x->exc_mask;
	x->entries = sift_exc_entries(c->exc);
	x->payload_buf = (const uint8 *) (x->entries + x->n_entries + 1);
	cur->exc = x;
	return x;
}

/* The values of one batch: SIFT_VEC_LEN of them and the pad the kernels write past them */
static void *
cursor_num(SiftGranVecCursor *cur)
{
	if (cur->num == NULL)
		cur->num = palloc((SIFT_VEC_LEN + SIFT_COL_PAD / 8 + 8) * sizeof(int64));
	return cur->num;
}

/* Integers [k0, k1) of the nonnull values: through the cascade opened once for the granule when the body is one */
static void
cursor_ints(SiftGranVecCursor *cur, int k0, int k1, int64 *out)
{
	const SiftChunk *c = &cur->chunk;

	if (!cur->prepared)
	{
		cur->cc = sift_chunk_cc_open(c);
		cur->prepared = true;
	}
	if (cur->cc == NULL)
		sift_chunk_ints(c, k0, k1, out);
	else if (k1 - k0 == c->nnonnull)
		sift_cc_decode(cur->cc, out);
	else
		sift_cc_decode_range(cur->cc, k0, k1 - k0, out);
}

static const uint32 *
cursor_dict_codes(SiftGranVecCursor *cur, int k0)
{
	const SiftChunk *c = &cur->chunk;

	if (!cur->prepared)
	{
		const char *codes;
		uint32		codes_len;

		want(c, c->enc == SIFT_CENC_DICT_CODE);
		sift_chunk_dict(c, &cur->dict, &codes, &codes_len);
		cur->dict_ready = true;
		if (c->nnonnull > 0)
		{
			/* check-memory: allow the dictionary codes of one chunk of a granule, at most SIFT_GRANULE_ROWS */
			cur->dict_codes = palloc(SIFT_CC_CAP32(c->nnonnull) * sizeof(uint32));
			sift_cc_blob_u32(codes, codes_len, c->nnonnull, cur->dict.n, cur->dict_codes);
		}
		cur->prepared = true;
	}
	return cur->dict_codes != NULL ? cur->dict_codes + k0 : NULL;
}

/* Doubles [k0, k1): an ALP chunk is decoded whole once, the others by the range */
static const double *
cursor_f8(SiftGranVecCursor *cur, int k0, int k1)
{
	const SiftChunk *c = &cur->chunk;
	double	   *vals = cursor_num(cur);

	want(c, is_f8_enc(c->enc));
	if (c->enc != SIFT_CENC_ALP)
	{
		sift_chunk_f8(c, k0, k1, vals);
		return vals;
	}
	if (cur->alp_all == NULL)
	{
		cur->alp_all = palloc((c->nnonnull + SIFT_COL_PAD / 8 + 8) * sizeof(double));
		sift_chunk_f8(c, 0, c->nnonnull, cur->alp_all);
	}
	return cur->alp_all + k0;
}

/* The strings [k0, k1) as pointers and lengths: those of a block, a symbol table, a dictionary or a 16-byte chunk are decoded whole once and kept for the granule */
static void
cursor_strs(SiftGranVecCursor *cur, int k0, int k1, const char ***p, uint32 **len)
{
	const SiftChunk *c = &cur->chunk;
	int			nn = c->nnonnull;

	want(c, is_str_enc(c->enc));
	if (!cur->windowed && (c->enc == SIFT_CENC_STR_BLOCK || c->enc == SIFT_CENC_STR_FSST || c->enc == SIFT_CENC_FIXED16 || c->enc == SIFT_CENC_DICT_CODE))
	{
		if (cur->str_p == NULL)
		{
			/* check-memory: allow the strings of one chunk of a granule, at most SIFT_GRANULE_ROWS */
			cur->str_p = palloc(Max(nn, 1) * sizeof(char *));
			/* check-memory: allow the strings of one chunk of a granule, at most SIFT_GRANULE_ROWS */
			cur->str_len = palloc(Max(nn, 1) * sizeof(uint32));
			sift_chunk_strs_own(c, 0, nn, cur->str_p, cur->str_len, &cur->str_own);
		}
		*p = cur->str_p + k0;
		*len = cur->str_len + k0;
		return;
	}
	if (cur->batch_p == NULL)
	{
		cur->batch_p = palloc(SIFT_VEC_LEN * sizeof(char *));
		cur->batch_len = palloc(SIFT_VEC_LEN * sizeof(uint32));
	}
	sift_chunk_strs(c, k0, k1, cur->batch_p, cur->batch_len);
	*p = cur->batch_p;
	*len = cur->batch_len;
}

#if defined(__x86_64__)
SIFT_TARGET_AVX2 static void
narrow_i64_i32_avx2(const int64 *src, int n, int32 *dst)
{
	int			r = 0;

	for (; r + 8 <= n; r += 8)
	{
		__m256i		a = _mm256_loadu_si256((const __m256i *) (src + r));
		__m256i		b = _mm256_loadu_si256((const __m256i *) (src + r + 4));
		__m256i		shuf_a = _mm256_shuffle_epi32(a, _MM_SHUFFLE(2, 0, 2, 0));
		__m256i		shuf_b = _mm256_shuffle_epi32(b, _MM_SHUFFLE(2, 0, 2, 0));
		__m128i		lo = _mm_unpacklo_epi64(_mm256_castsi256_si128(shuf_a), _mm256_extracti128_si256(shuf_a, 1));
		__m128i		hi = _mm_unpacklo_epi64(_mm256_castsi256_si128(shuf_b), _mm256_extracti128_si256(shuf_b, 1));

		_mm_storeu_si128((__m128i *) (dst + r), lo);
		_mm_storeu_si128((__m128i *) (dst + r + 4), hi);
	}
	for (; r < n; r++)
		dst[r] = (int32) src[r];
}

SIFT_TARGET_AVX2 static void
i64_to_bool_avx2(const int64 *src, int n, uint8 *dst)
{
	const __m256i zero = _mm256_setzero_si256();
	int			r = 0;

	for (; r + 8 <= n; r += 8)
	{
		__m256i		a = _mm256_cmpeq_epi64(_mm256_loadu_si256((const __m256i *) (src + r)), zero);
		__m256i		b = _mm256_cmpeq_epi64(_mm256_loadu_si256((const __m256i *) (src + r + 4)), zero);
		uint32		m = (~((uint32) _mm256_movemask_pd(_mm256_castsi256_pd(a)) |
						   ((uint32) _mm256_movemask_pd(_mm256_castsi256_pd(b)) << 4))) & 0xFFu;

		for (int i = 0; i < 8; i++)
			dst[r + i] = (uint8) ((m >> i) & 1);
	}
	for (; r < n; r++)
		dst[r] = src[r] != 0;
}
#endif

static void
cursor_fill_ints(SiftGranVecCursor *cur, int k0, int k1, int nrows, SiftVec *dst, const uint64 *valid)
{
	const SiftChunk *c = &cur->chunk;
	int64	   *vals;

	want(c, is_int_enc(c->enc));
	if (c->enc == SIFT_CENC_NUM64)
		dst->scale = (int16) *(const int64 *) c->body;
	if (dst->all_valid)
	{
		if (dst->type == SVEC_I64 || dst->type == SVEC_NUM64)
		{
			vals = cursor_num(cur);
			cursor_ints(cur, k0, k1, vals);
			if (nrows > 0)
				memcpy(dst->data, vals, (size_t) nrows * sizeof(int64));
			return;
		}
		vals = cursor_num(cur);
		cursor_ints(cur, k0, k1, vals);
		if (dst->type == SVEC_I32)
		{
			int32	   *o = (int32 *) dst->data;

#if defined(__x86_64__)
			if (sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
			{
				narrow_i64_i32_avx2(vals, nrows, o);
				return;
			}
#endif
			for (int r = 0; r < nrows; r++)
				o[r] = (int32) vals[r];
			return;
		}
		{
			uint8	   *o = (uint8 *) dst->data;

#if defined(__x86_64__)
			if (sift_cpu.active >= SIFT_SIMD_AVX2 && (sift_cpu.flags & SIFT_CPU_AVX2))
			{
				i64_to_bool_avx2(vals, nrows, o);
				return;
			}
#endif
			for (int r = 0; r < nrows; r++)
				o[r] = vals[r] != 0;
			return;
		}
	}
	vals = cursor_num(cur);
	cursor_ints(cur, k0, k1, vals);
	if (dst->type == SVEC_BOOL)
	{
		uint8	   *o = (uint8 *) dst->data;

		for (int r = 0, k = 0; r < nrows; r++)
			o[r] = word_bit(valid, r) ? vals[k++] != 0 : 0;
	}
	else if (dst->type == SVEC_I32)
	{
		int32	   *o = (int32 *) dst->data;

		for (int r = 0, k = 0; r < nrows; r++)
			o[r] = word_bit(valid, r) ? (int32) vals[k++] : 0;
	}
	else
	{
		int64	   *o = (int64 *) dst->data;

		for (int r = 0, k = 0; r < nrows; r++)
			o[r] = word_bit(valid, r) ? vals[k++] : 0;
	}
}

static void
cursor_fill_strs(SiftGranVecCursor *cur, int k0, int k1, int nrows, SiftVec *dst, const uint64 *valid)
{
	const char **p;
	uint32	   *len;
	int			k = 0;

	cursor_strs(cur, k0, k1, &p, &len);
	if (dst->type == SVEC_STRVIEW)
	{
		SiftStrView *o = dst->data;

		for (int r = 0; r < nrows; r++)
		{
			if (dst->all_valid || word_bit(valid, r))
			{
				o[r] = sift_vstr_make(p[k], len[k]);
				k++;
			}
			else
				memset(&o[r], 0, sizeof(o[r]));
		}
		return;
	}
	want(&cur->chunk, dst->type == SVEC_NUM128 || dst->type == SVEC_UUID || dst->type == SVEC_INTERVAL);
	for (int r = 0; r < nrows; r++)
	{
		uint64	   *o = (uint64 *) ((char *) dst->data + (size_t) r * 16);

		if (!(dst->all_valid || word_bit(valid, r)))
			o[0] = o[1] = 0;
		else if (len[k] != 16)
			SIFT_DAMAGE_DATA(NULL, errmsg("sift: a 16-byte chunk holds a value of %u bytes", len[k]));
		else if (dst->type == SVEC_UUID)
		{
			o[0] = load_be64(p[k]);
			o[1] = load_be64(p[k] + 8);
			k++;
		}
		else
			memcpy(o, p[k++], 16);
	}
}

static void
cursor_decode(SiftGranVecCursor *cur, uint32 row_off, uint16 nrows, SiftVec *dst, const SiftVariantExcStream **exc_out)
{
	const SiftChunk *c = &cur->chunk;
	int			k0,
				k1;
	uint64		local[SIFT_VEC_WORDS];
	const uint64 *valid = local;

	if (nrows > SIFT_VEC_LEN || row_off + nrows > c->nrows)
		cursor_bad_rows(cur, row_off, nrows);
	if (row_off < cur->rank_word * 64)
		cur->rank_word = cur->rank_sum = 0;
	k0 = sift_chunk_rank_advance(c, &cur->rank_word, &cur->rank_sum, row_off);
	k1 = sift_chunk_rank_advance(c, &cur->rank_word, &cur->rank_sum, row_off + nrows);
	validity_slice(c, row_off, nrows, local);
	dst->len = nrows;
	dst->dense = true;
	dst->sel = NULL;
	dst->scale = 0;
	dst->dict = NULL;
	dst->all_valid = k1 - k0 == nrows;
	if (!dst->all_valid)
		memcpy(dst->valid, local, sizeof(local));
	else
		valid = NULL;
	if (exc_out != NULL)
		*exc_out = cursor_exc(cur);

	switch (dst->type)
	{
		case SVEC_BOOL:
		case SVEC_I32:
		case SVEC_I64:
		case SVEC_NUM64:
			cursor_fill_ints(cur, k0, k1, nrows, dst, valid);
			break;
		case SVEC_F64:
			{
				const double *vals = cursor_f8(cur, k0, k1);
				double	   *o = dst->data;

				if (dst->all_valid)
				{
					if (nrows > 0)
						memcpy(o, vals, (size_t) nrows * sizeof(double));
				}
				else
				{
					for (int r = 0, k = 0; r < nrows; r++)
						o[r] = word_bit(valid, r) ? vals[k++] : 0;
				}
			}
			break;
		case SVEC_DICT32:
			{
				const uint32 *code = cursor_dict_codes(cur, k0);
				uint32	   *o = (uint32 *) dst->data;

				if (dst->all_valid)
				{
					if (nrows > 0)
						memcpy(o, code, (size_t) nrows * sizeof(uint32));
				}
				else
				{
					int			k = 0;

					for (int r = 0; r < nrows; r++)
						o[r] = word_bit(valid, r) ? code[k++] : 0;
				}
				dst->dict = &cur->dict;
			}
			break;
		default:
			cursor_fill_strs(cur, k0, k1, nrows, dst, valid);
			break;
	}
	memset((char *) dst->data + (size_t) nrows * sift_vec_cell_size(dst->type), 0, SIFT_VEC_PAD);
}

SiftStrView *
sift_granule_dict_views(const SiftGranuleDict *dict, MemoryContext cx)
{
	SiftStrView *dict_sv = MemoryContextAllocAligned(cx, Max(dict->n, 1) * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);

	for (uint32 d = 0; d < dict->n; d++)
		dict_sv[d] = sift_vstr_make(dict->bytes + dict->off[d], dict->off[d + 1] - dict->off[d]);
	return dict_sv;
}

uint32
sift_granule_dict_materialize_range(SiftVec *v, uint32 lo, uint32 hi, uint32 n, const SiftStrView *dict_sv, SiftStrView *out)
{
	const SiftGranuleDict *dict = v->dict;
	const uint32 *codes = v->data;
	const uint64 *valid = v->all_valid ? NULL : v->valid;

	if (v->type != SVEC_DICT32 || dict == NULL)
		return 0;
	if (hi > n)
		hi = n;
	if (lo > hi)
		lo = hi;
	for (uint32 e = lo; e < hi; e++)
	{
		if (valid == NULL || ((valid[e >> 6] >> (e & 63)) & 1))
			out[e] = dict_sv[codes[e]];
		else
			out[e] = (SiftStrView) {0};
	}
	v->type = SVEC_STRVIEW;
	v->data = out;
	v->dict = NULL;
	return hi - lo;
}

void
sift_vec_cursor_decode(SiftGranVecCursor *cur, uint32 row_off, uint16 nrows, SiftVec *dst, const SiftVariantExcStream **exc_out)
{
	MemoryContext old = MemoryContextSwitchTo(cur->cx);

	cursor_decode(cur, row_off, nrows, dst, exc_out);
	MemoryContextSwitchTo(old);
}

/*
 * One batch of a column on its own: the cursor that decoded it is let go but for what dst points to (the dictionary is copied out of it; the chunk, the strings and the exceptions stay
 * while a view or a stream of the batch names them, and are freed when nothing of the batch points into them)
 */
void
sift_granule_decode_vec(const SiftGranuleView *v, int col, uint16 row_off, uint16 nrows, SiftVec *dst, const SiftVariantExcStream **exc_out)
{
	SiftGranVecCursor cur;
	bool		views = dst->type == SVEC_STRVIEW || dst->type == SVEC_UUID || dst->type == SVEC_NUM128 || dst->type == SVEC_INTERVAL;

	sift_vec_cursor_open(v, col, dst->type, &cur);
	cur.windowed = true;
	sift_vec_cursor_decode(&cur, row_off, nrows, dst, exc_out);
	if (cur.dict_ready)
	{
		SiftGranuleDict *d = palloc(sizeof(SiftGranuleDict));

		*d = cur.dict;
		dst->dict = d;
		cur.dict_ready = false;
	}
	if (cur.cc != NULL)
	{
		sift_cc_close(cur.cc);
		cur.cc = NULL;
	}
	if (cur.exc == NULL)
	{
		if (views)
			sift_chunk_release_strs(&cur.chunk);
		else
			sift_chunk_close(&cur.chunk);
	}
	else if (cur.chunk.owned & SIFT_CHUNK_OWN_VALID)
	{
		pfree((void *) cur.chunk.validity);
		cur.chunk.owned &= ~SIFT_CHUNK_OWN_VALID;
	}
	cur.open = false;
	cur.exc = NULL;
	cur.exc_mask_own = NULL;
	if (views)
		cur.str_own = (SiftStrOwn) {0};
	sift_vec_cursor_close(&cur);
}

bool
sift_granule_array_layout_valid(const SiftGranuleView *v, int col, SiftArrayLayout *out, uint64 *doc_valid)
{
	SiftChunk	c;
	int			n = v->hdr->nrows,
				nb = (n + 63) / 64 + 1;
	int64	   *vals;
	bool	   *isnull;
	int			k;

	if (col < 0 || col + 1 >= v->hdr->nchunks)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: column %d is not in the granule", col)));
	sift_chunk_open(v, col + 1, &c);
	if (c.enc != SIFT_CENC_LIST_LEN && c.enc != SIFT_CENC_ALL_NULL)
	{
		sift_chunk_close(&c);
		return false;
	}
	if ((c.ref->flags & SIFT_CHUNK_ELEMS) || c.nrows != n)
		SIFT_FAIL_CORRUPT("sift: the lengths of the arrays of column %d count %d rows of a granule of %d", col, c.nrows, n);
	if (c.enc == SIFT_CENC_ALL_NULL)
	{
		const uint32 *zeros = palloc0(Max(n + 1, nb) * sizeof(uint32));

		sift_chunk_close(&c);
		*out = (SiftArrayLayout) {.n_parents = n,.n_elems = 0,.block_elem_off = zeros,.lengths = zeros,.offsets = zeros};
		return true;
	}
	vals = palloc(Max(n, 1) * sizeof(int64));
	isnull = palloc(Max(n, 1));
	sift_chunk_ints(&c, 0, c.nnonnull, vals);
	k = c.nnonnull;
	for (int i = n - 1; i >= 0; i--)
	{
		const bool	valid = sift_chunk_row_valid(&c, i);

		isnull[i] = !valid;
		vals[i] = valid ? vals[--k] : 0;
		if (doc_valid != NULL && valid)
			doc_valid[i >> 6] |= UINT64CONST(1) << (i & 63);
	}
	sift_array_layout_from_lengths(vals, isnull, n, out);
	if (((const uint32 *) c.body)[1] != out->n_elems || memcmp(c.body + 8, out->block_elem_off, nb * sizeof(uint32)) != 0)
		SIFT_FAIL_CORRUPT("sift: the lengths of the arrays of column %d sum to %u elements, their header says another layout", col, out->n_elems);
	sift_chunk_close(&c);
	pfree(vals);
	pfree(isnull);
	return true;
}

bool
sift_granule_array_layout(const SiftGranuleView *v, int col, SiftArrayLayout *out)
{
	return sift_granule_array_layout_valid(v, col, out, NULL);
}

void
sift_array_layout_from_lengths(const int64 *len, const bool *isnull, uint32 n, SiftArrayLayout *out)
{
	uint32	   *lengths = palloc(Max(n, 1) * sizeof(uint32));
	uint32	   *offsets = palloc((n + 1) * sizeof(uint32));
	uint32	   *blocks = palloc(((n + 63) / 64 + 1) * sizeof(uint32));

	offsets[0] = 0;
	for (uint32 i = 0; i < n; i++)
	{
		const int64 l = isnull[i] ? 0 : len[i];

		if (l < 0 || l > (int64) (PG_UINT32_MAX - offsets[i]))
			SIFT_FAIL_CORRUPT("sift: array %u of a granule has " INT64_FORMAT " elements after %u", i, l, offsets[i]);
		lengths[i] = (uint32) l;
		offsets[i + 1] = offsets[i] + lengths[i];
	}
	for (uint32 k = 0; k <= (n + 63) / 64; k++)
		blocks[k] = offsets[Min(k * 64, n)];
	*out = (SiftArrayLayout) {.n_parents = n,.n_elems = offsets[n],.block_elem_off = blocks,.lengths = lengths,.offsets = offsets};
}

int
sift_array_layout_runs(const SiftArrayLayout *lay, const uint64 *mask, int off, int n, uint32 (*runs)[2], int max_runs)
{
	int			nruns = 0;

	if (max_runs <= 0 || n <= 0 || lay->n_elems == 0)
		return 0;
	for (int w = 0; w < (n + 63) / 64; w++)
	{
		uint64		bits = mask != NULL ? mask[w] : ~UINT64CONST(0);

		if (w * 64 + 64 > n)
			bits &= (UINT64CONST(1) << (n - w * 64)) - 1;
		for (; bits != 0; bits &= bits - 1)
		{
			const uint32 r = (uint32) (off + w * 64 + __builtin_ctzll(bits));
			const uint32 lo = lay->offsets[r];
			const uint32 hi = lay->offsets[r + 1];

			if (lo == hi)
				continue;
			if (nruns > 0 && runs[nruns - 1][1] == lo)
				runs[nruns - 1][1] = hi;
			else if (nruns < max_runs)
			{
				runs[nruns][0] = lo;
				runs[nruns][1] = hi;
				nruns++;
			}
			else
				runs[nruns - 1][1] = hi;
		}
	}
	return nruns;
}

/* The bits set among the first nrows of a bitmap stored in whole 8-byte words */
static uint32
bitmap_rows(const uint8 *bm, int nrows)
{
	uint32		n = 0;

	for (int w = 0; w * 64 < nrows; w++)
	{
		uint64		word;

		memcpy(&word, bm + w * 8, 8);
		n += sift_pc64(nrows - w * 64 >= 64 ? word : word & ((UINT64CONST(1) << (nrows - w * 64)) - 1));
	}
	return n;
}

void
sift_key_present_check(const SiftKeyPresentHdr *h, int nrows)
{
	const uint16 *rows = (const uint16 *) (h + 1);
	uint32		named = h->count;

	if (h->mode == SIFT_KP_BITMAP)
		named = bitmap_rows((const uint8 *) rows, nrows);
	else
		for (uint32 i = 0; i < h->count; i++)
			if (rows[i] >= nrows || (i > 0 && rows[i] <= rows[i - 1]))
				SIFT_FAIL_CORRUPT("sift: row %u of a key of a chunk of %d rows is out of order or past its rows", i, nrows);
	if ((h->mode == SIFT_KP_NEG_ARRAY16 ? nrows - named : named) != h->npresent)
		SIFT_FAIL_CORRUPT("sift: a key is on %u of the %d rows of a chunk, its rows name %u", h->npresent, nrows, named);
}

void
sift_vec_cursor_open_key_present(const SiftGranuleView *v, int col, SiftGranVecCursor *cur)
{
	const SiftChunkRef *ref;

	*cur = (SiftGranVecCursor) {.cx = CurrentMemoryContext};
	if (col < 0 || col + 1 >= v->hdr->nchunks)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: column %d is not in the granule", col));
	ref = &v->hdr->chunks[col + 1];
	if (!(ref->enc & SIFT_ENC_KEY_ANY))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: column %d of the granule keeps no rows of a key", col)));
	cur->chunk.view = v;
	cur->chunk.ref = ref;
	cur->chunk.idx = col + 1;
	if (ref->enc & SIFT_ENC_KEY_ALL_ABSENT)
		cur->keyp_const = 1;
	else if (ref->enc & SIFT_ENC_KEY_ALL_PRESENT)
		cur->keyp_const = 2;
	else
	{
		sift_chunk_open(v, col + 1, &cur->chunk);
		cur->open = true;
	}
}

SiftMaskState
sift_vec_cursor_key_present(SiftGranVecCursor *cur, uint16 row_off, uint16 nrows, uint64 *out_mask)
{
	const SiftChunk *c = &cur->chunk;
	int			hits = 0;

	if (cur->keyp_const != 0)
		return cur->keyp_const == 1 ? SIFT_MASK_ALL_ZERO : SIFT_MASK_ALL_ONE;
	if (nrows > SIFT_VEC_LEN || (uint32) row_off + nrows > c->nrows)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: rows %u..%u of column %d are not in its chunk of %d rows", row_off, row_off + nrows, c->idx - 1, c->nrows));
	if (c->ref->enc & SIFT_ENC_KEY_EQ_VALID)
		validity_slice(c, row_off, nrows, out_mask);
	else if (c->keyp->mode == SIFT_KP_BITMAP)
		bits_slice((const uint8 *) (c->keyp + 1), (c->nrows + 7) >> 3, row_off, nrows, out_mask);
	else
	{
		const uint16 *rows = (const uint16 *) (c->keyp + 1);
		uint32		lo = (cur->keyp_idx > 0 && rows[cur->keyp_idx - 1] >= row_off) ? 0 : cur->keyp_idx,
					hi = c->keyp->count;

		memset(out_mask, 0, SIFT_VEC_WORDS * sizeof(uint64));
		if (c->keyp->mode != SIFT_KP_ARRAY16)
			memset(out_mask, 0xFF, (size_t) (nrows >> 6) * 8);
		if (c->keyp->mode != SIFT_KP_ARRAY16 && (nrows & 63))
			out_mask[nrows >> 6] = (UINT64CONST(1) << (nrows & 63)) - 1;
		SIFT_BISECT(uint32, m, lo, hi, rows[m] < row_off);
		for (; lo < c->keyp->count && rows[lo] < row_off + nrows; lo++)
			out_mask[(rows[lo] - row_off) >> 6] ^= UINT64CONST(1) << ((rows[lo] - row_off) & 63);
		cur->keyp_idx = lo;
	}
	for (int w = 0; w < SIFT_VEC_WORDS; w++)
		hits += sift_pc64(out_mask[w]);
	return hits == 0 ? SIFT_MASK_ALL_ZERO : hits == nrows ? SIFT_MASK_ALL_ONE : SIFT_MASK_BITS;
}

SiftMaskState
sift_granule_decode_key_present(const SiftGranuleView *v, int col, uint16 row_off, uint16 nrows, uint64 *out_mask)
{
	SiftGranVecCursor cur;
	SiftMaskState st;

	sift_vec_cursor_open_key_present(v, col, &cur);
	st = sift_vec_cursor_key_present(&cur, row_off, nrows, out_mask);
	sift_vec_cursor_close(&cur);
	return st;
}
