/*
 * col/shred/dyn_io.c - Dynamic JSONB lookup, zone/skip pruning, Jsonb reconstruction & SEC_DYN_JSONB wire I/O.
 *
 * check-memory: allow-allocs bounded to one deserialized SEC_DYN_JSONB part
 */
#include "core/host.h"

#include "port/pg_crc32c.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/numeric.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/shred/dyn_int.h"
#include "core/compat.h"

static uint32
dyn_crc32c(const void *data, uint64 len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return (uint32) crc;
}

SiftDynStats
sift_dyn_part_stats(const SiftDynPart *p)
{
	return p->stats;
}

int16
sift_dyn_part_attno(const SiftDynPart *p)
{
	return p->jsonb_att;
}

int
sift_dyn_find_subcol(const SiftDynPart *p, const char *key, uint32 klen)
{
	uint32		lo = 0,
				hi = p->nsubcols;

	while (lo < hi)
	{
		uint32		mid = lo + ((hi - lo) >> 1);
		const DynSubcol *sc = &p->subcols[mid];
		uint32		m = Min(sc->name_len, klen);
		int			c = memcmp(p->key_names + sc->name_off, key, m);

		if (c == 0)
			c = sc->name_len < klen ? -1 : sc->name_len > klen;
		if (c < 0)
			lo = mid + 1;
		else if (c > 0)
			hi = mid;
		else
			return (int) mid;
	}
	return -1;
}

uint16
sift_dyn_subcol_type_mask(const SiftDynPart *p, int subcol)
{
	if (subcol < 0 || (uint32) subcol >= p->nsubcols)
		return 0;
	return p->subcols[subcol].type_mask;
}

const SiftDynZone *
sift_dyn_subcol_zone(const SiftDynPart *p, int subcol, uint32 g)
{
	if (subcol < 0 || (uint32) subcol >= p->nsubcols || g >= p->stats.ngranules)
		return NULL;
	return &p->subcols[subcol].zones[g];
}

/* Zone & bloom skip pruning (NEVER disabled by mixed types or >4 KB blobs) */
bool
sift_dyn_zone_may_match_i64(const SiftDynZone *z, int64 lo, int64 hi)
{
	if (z == NULL || !(z->flags & SIFT_DYN_Z_HAS_INT))
		return false;
	return z->imax >= lo && z->imin <= hi;
}

bool
sift_dyn_skip_may_match_i64(const SiftDynZone *z, int64 val)
{
	uint64		bits;

	if (!sift_dyn_zone_may_match_i64(z, val, val))
		return false;
	bits = dyn_bloom_i64(val);
	return (z->bloom & bits) == bits;
}

bool
sift_dyn_skip_may_match_str(const SiftDynZone *z, const char *s, uint32 slen)
{
	uint64		bits;

	if (z == NULL)
		return false;
	if (slen > SIFT_DYN_BLOB_THRESHOLD)
		return (z->flags & SIFT_DYN_Z_HAS_BLOB) != 0;
	if (!(z->flags & SIFT_DYN_Z_HAS_STR))
		return false;
	if (slen < z->str_min_len || slen > z->str_max_len)
		return false;
	bits = dyn_bloom_str(s, slen);
	return (z->bloom & bits) == bits;
}

static bool
subcol_read_row(const SiftDynPart *p, const DynSubcol *sc, uint32 row, SiftDynValue *out)
{
	uint8		tag;

	if (sc->tags == NULL)
		return false;
	tag = sc->tags[row];

	memset(out, 0, sizeof(*out));
	out->tag = (SiftDynTypeTag) tag;
	if (tag == SIFT_DYN_ABSENT)
		return false;
	if (tag == SIFT_DYN_NULL)
		return true;
	if (tag == sc->dominant_tag)
	{
		if (tag == SIFT_DYN_INT64)
			out->i = sc->iv[row];
		else if (tag == SIFT_DYN_BOOL)
			out->b = sc->iv[row] != 0;
		else if (tag == SIFT_DYN_FLOAT64)
			out->f = sc->fv[row];
		else if (tag == SIFT_DYN_STRING || tag == SIFT_DYN_ARRAY || tag == SIFT_DYN_OBJECT)
		{
			out->s = p->str_arena + sc->soff[row];
			out->slen = sc->slen[row];
		}
		return true;
	}
	{
		uint32		lo = 0,
					hi = sc->nvariants;

		while (lo < hi)
		{
			uint32		mid = lo + ((hi - lo) >> 1);

			if (sc->variants[mid].row < row)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo < sc->nvariants && sc->variants[lo].row == row)
		{
			const DynVariantSlot *vs = &sc->variants[lo];

			if (tag == SIFT_DYN_INT64)
				out->i = vs->v.i;
			else if (tag == SIFT_DYN_BOOL)
				out->b = vs->b != 0;
			else if (tag == SIFT_DYN_FLOAT64)
				out->f = vs->v.f;
			else if (tag == SIFT_DYN_BLOB)
			{
				out->s = p->blob_arena + vs->v.s.off;
				out->slen = vs->v.s.len;
			}
			else
			{
				out->s = p->str_arena + vs->v.s.off;
				out->slen = vs->v.s.len;
			}
			return true;
		}
	}
	return false;
}

bool
sift_dyn_get_value(const SiftDynPart *p, uint32 row, const char *key, uint32 klen, SiftDynValue *out)
{
	int			sc;

	if (row >= p->stats.nrows)
		return false;
	sc = sift_dyn_find_subcol(p, key, klen);
	if (sc >= 0)
		return subcol_read_row(p, &p->subcols[sc], row, out);
	if (p->res_row_off == NULL)
		return false;
	for (uint64 i = p->res_row_off[row]; i < p->res_row_off[row + 1]; i++)
	{
		const DynResEntry *re = &p->res_entries[i];

		if (re->key_len == klen && memcmp(p->key_names + re->key_off, key, klen) == 0)
		{
			memset(out, 0, sizeof(*out));
			out->tag = (SiftDynTypeTag) re->tag;
			if (re->tag == SIFT_DYN_INT64)
				out->i = re->v.i;
			else if (re->tag == SIFT_DYN_BOOL)
				out->b = re->b != 0;
			else if (re->tag == SIFT_DYN_FLOAT64)
				out->f = re->v.f;
			else if (re->tag == SIFT_DYN_BLOB)
			{
				out->s = p->blob_arena + re->v.s.off;
				out->slen = re->v.s.len;
			}
			else if (re->tag >= SIFT_DYN_STRING)
			{
				out->s = p->str_arena + re->v.s.off;
				out->slen = re->v.s.len;
			}
			return true;
		}
	}
	return false;
}

static void
push_jb_kv(SiftJsonbBuild *st, const char *key, uint32 klen, const SiftDynValue *val)
{
	JsonbValue	jk,
				jv;

	jk.type = jbvString;
	jk.val.string.val = (char *) key;
	jk.val.string.len = (int) klen;
	(void) sift_jsonb_push(st, WJB_KEY, &jk);
	switch (val->tag)
	{
		case SIFT_DYN_NULL:
			jv.type = jbvNull;
			(void) sift_jsonb_push(st, WJB_VALUE, &jv);
			break;
		case SIFT_DYN_BOOL:
			jv.type = jbvBool;
			jv.val.boolean = val->b;
			(void) sift_jsonb_push(st, WJB_VALUE, &jv);
			break;
		case SIFT_DYN_INT64:
			jv.type = jbvNumeric;
			jv.val.numeric = DatumGetNumeric(DirectFunctionCall1(int8_numeric, Int64GetDatum(val->i)));
			(void) sift_jsonb_push(st, WJB_VALUE, &jv);
			break;
		case SIFT_DYN_FLOAT64:
			jv.type = jbvNumeric;
			jv.val.numeric = DatumGetNumeric(DirectFunctionCall1(float8_numeric, Float8GetDatum(val->f)));
			(void) sift_jsonb_push(st, WJB_VALUE, &jv);
			break;
		case SIFT_DYN_STRING:
		case SIFT_DYN_BLOB:
			jv.type = jbvString;
			jv.val.string.val = (char *) val->s;
			jv.val.string.len = (int) val->slen;
			(void) sift_jsonb_push(st, WJB_VALUE, &jv);
			break;
		case SIFT_DYN_ARRAY:
		case SIFT_DYN_OBJECT:
			jv.type = jbvBinary;
			jv.val.binary.data = (JsonbContainer *) val->s;
			jv.val.binary.len = (int) val->slen;
			(void) sift_jsonb_push(st, WJB_VALUE, &jv);
			break;
		default:
			jv.type = jbvNull;
			(void) sift_jsonb_push(st, WJB_VALUE, &jv);
			break;
	}
}

Jsonb *
sift_dyn_reconstruct_jsonb(const SiftDynPart *p, uint32 row)
{
	SiftJsonbBuild st = {0};
	JsonbValue *res;

	if (row >= p->stats.nrows)
		return NULL;
	(void) sift_jsonb_push(&st, WJB_BEGIN_OBJECT, NULL);
	for (uint32 s = 0; s < p->nsubcols; s++)
	{
		SiftDynValue v;

		if (subcol_read_row(p, &p->subcols[s], row, &v))
			push_jb_kv(&st, p->key_names + p->subcols[s].name_off, p->subcols[s].name_len, &v);
	}
	for (uint64 i = p->res_row_off[row]; i < p->res_row_off[row + 1]; i++)
	{
		const DynResEntry *re = &p->res_entries[i];
		SiftDynValue v = {.tag = (SiftDynTypeTag) re->tag, .b = re->b != 0};

		if (re->tag == SIFT_DYN_INT64)
			v.i = re->v.i;
		else if (re->tag == SIFT_DYN_FLOAT64)
			v.f = re->v.f;
		else if (re->tag == SIFT_DYN_BLOB)
		{
			v.s = p->blob_arena + re->v.s.off;
			v.slen = re->v.s.len;
		}
		else if (re->tag >= SIFT_DYN_STRING)
		{
			v.s = p->str_arena + re->v.s.off;
			v.slen = re->v.s.len;
		}
		push_jb_kv(&st, p->key_names + re->key_off, re->key_len, &v);
	}
	res = sift_jsonb_push(&st, WJB_END_OBJECT, NULL);
	return JsonbValueToJsonb(res);
}

#define SIFT_DYN_WIRE_ZSTD			0x0001u
#define SIFT_DYN_WIRE_LZ4			0x0002u
#define SIFT_DYN_WIRE_COMPACT_RES	0x0004u
#define SIFT_DYN_WIRE_COMPACT_BOOL	0x0008u
#define SIFT_DYN_WIRE_ZONES_ONLY	0x0010u
#define SIFT_DYN_COMPRESS_MIN		256u

#define SIFT_DYN_SC_UNIFORM_TAG		0x01u
#define SIFT_DYN_SC_INT8			0x02u
#define SIFT_DYN_SC_INT32			0x04u
#define SIFT_DYN_SC_SOFF_U16		0x08u
#define SIFT_DYN_SC_SOFF_U32		0x10u
#define SIFT_DYN_SC_SLEN_U8			0x20u
#define SIFT_DYN_SC_SLEN_U16		0x40u

typedef struct DynWireHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nrows;
	uint32		ngranules;
	uint32		granule_rows;
	uint32		blob_threshold;
	uint32		nsubcols;
	uint32		n_distinct_keys;
	uint64		key_names_len;
	uint64		str_arena_len;
	uint64		blob_arena_len;
	uint64		n_res_entries;
	uint64		raw_input_bytes;
	uint32		mixed_type_subcols;
	uint32		blob_values;
	uint32		crc32c;
	int16		jsonb_att;		/* source table AttrNumber (0 = legacy/unknown) */
	uint16		pad2;
} DynWireHdr;

typedef struct DynWireSubcol
{
	uint32		name_off;
	uint32		name_len;
	uint8		dominant_tag;
	uint8		sc_flags;
	uint16		type_mask;
	uint32		nvariants;
} DynWireSubcol;

static void
buf_write(char **buf, uint64 *len, uint64 *cap, const void *src, uint64 n)
{
	if (n == 0)
		return;
	if (*len + n > *cap)
	{
		*cap = Min((uint64) MaxAllocSize, Max(*cap ? *cap * 2 : 4096, *len + n));
		*buf = *buf ? repalloc(*buf, (Size) *cap) : MemoryContextAlloc(CurrentMemoryContext, (Size) *cap);
	}
	memcpy(*buf + *len, src, n);
	*len += n;
}

/* Writes the n values of src, each cast to T */
#define DYN_WRITE_NARROW(T, buf, len, cap, src, n) \
	do { \
		T		   *narrow_ = palloc((Size) Max((n), 1) * sizeof(T)); \
\
		for (uint32 r_ = 0; r_ < (n); r_++) \
			narrow_[r_] = (T) (src)[r_]; \
		buf_write((buf), (len), (cap), narrow_, (uint64) (n) * sizeof(T)); \
		pfree(narrow_); \
	} while (0)

static void *
dyn_serialize_impl(const SiftDynPart *p, bool zones_only, uint64 *len_out)
{
	char	   *raw = NULL;
	uint64		raw_len = 0,
				raw_cap = 0;
	uint16		flags = SIFT_DYN_WIRE_COMPACT_BOOL | (zones_only ? SIFT_DYN_WIRE_ZONES_ONLY | SIFT_DYN_WIRE_COMPACT_RES : 0);
	DynWireHdr	hdr = {
		.magic = SIFT_DYN_MAGIC, .version = SIFT_DYN_VERSION, .nrows = p->stats.nrows,
		.ngranules = p->stats.ngranules, .granule_rows = p->granule_rows, .blob_threshold = p->blob_threshold,
		.nsubcols = p->nsubcols, .n_distinct_keys = p->stats.n_distinct_keys,
		.key_names_len = p->key_names_len,
		.str_arena_len = zones_only ? 0 : p->str_arena_len,
		.blob_arena_len = zones_only ? 0 : p->blob_arena_len,
		.n_res_entries = zones_only ? 0 : p->n_res_entries,
		.raw_input_bytes = p->stats.raw_input_bytes, .mixed_type_subcols = p->stats.mixed_type_subcols,
		.blob_values = p->stats.blob_values, .jsonb_att = p->jsonb_att
	};

	if (p->n_res_entries == 0)
		flags |= SIFT_DYN_WIRE_COMPACT_RES;

	buf_write(&raw, &raw_len, &raw_cap, p->key_names, p->key_names_len);
	if (!zones_only)
	{
		buf_write(&raw, &raw_len, &raw_cap, p->str_arena, p->str_arena_len);
		buf_write(&raw, &raw_len, &raw_cap, p->blob_arena, p->blob_arena_len);
		if (p->n_res_entries > 0)
		{
			buf_write(&raw, &raw_len, &raw_cap, p->res_row_off, (uint64) (p->stats.nrows + 1) * sizeof(uint64));
			buf_write(&raw, &raw_len, &raw_cap, p->res_entries, p->n_res_entries * sizeof(DynResEntry));
		}
	}
	for (uint32 s = 0; s < p->nsubcols; s++)
	{
		const DynSubcol *sc = &p->subcols[s];
		uint8		sc_flags = 0;
		bool		uniform_tag = true;

		if (zones_only)
		{
			DynWireSubcol ws = {sc->name_off, sc->name_len, sc->dominant_tag, 0, sc->type_mask, 0};

			buf_write(&raw, &raw_len, &raw_cap, &ws, sizeof(ws));
			buf_write(&raw, &raw_len, &raw_cap, sc->zones, (uint64) p->stats.ngranules * sizeof(SiftDynZone));
			continue;
		}

		for (uint32 r = 0; r < p->stats.nrows; r++)
		{
			if (sc->tags[r] != sc->dominant_tag)
			{
				uniform_tag = false;
				break;
			}
		}
		if (uniform_tag)
			sc_flags |= SIFT_DYN_SC_UNIFORM_TAG;
		if (sc->dominant_tag == SIFT_DYN_INT64 && p->stats.nrows > 0)
		{
			int64		vmin = PG_INT64_MAX,
						vmax = PG_INT64_MIN;

			for (uint32 r = 0; r < p->stats.nrows; r++)
			{
				if (sc->iv[r] < vmin)
					vmin = sc->iv[r];
				if (sc->iv[r] > vmax)
					vmax = sc->iv[r];
			}
			if (vmin >= -128 && vmax <= 127)
				sc_flags |= SIFT_DYN_SC_INT8;
			else if (vmin >= PG_INT32_MIN && vmax <= PG_INT32_MAX)
				sc_flags |= SIFT_DYN_SC_INT32;
		}

		else if (sc->dominant_tag != SIFT_DYN_BOOL && sc->dominant_tag != SIFT_DYN_FLOAT64 && p->stats.nrows > 0)
		{
			uint64		max_off = 0;
			uint32		max_len = 0;

			for (uint32 r = 0; r < p->stats.nrows; r++)
			{
				if (sc->soff[r] > max_off)
					max_off = sc->soff[r];
				if (sc->slen[r] > max_len)
					max_len = sc->slen[r];
			}
			if (max_off <= PG_UINT16_MAX)
				sc_flags |= SIFT_DYN_SC_SOFF_U16;
			else if (max_off <= PG_UINT32_MAX)
				sc_flags |= SIFT_DYN_SC_SOFF_U32;
			if (max_len <= 255U)
				sc_flags |= SIFT_DYN_SC_SLEN_U8;
			else if (max_len <= PG_UINT16_MAX)
				sc_flags |= SIFT_DYN_SC_SLEN_U16;
		}

		{
			DynWireSubcol ws = {sc->name_off, sc->name_len, sc->dominant_tag, sc_flags, sc->type_mask, sc->nvariants};

			buf_write(&raw, &raw_len, &raw_cap, &ws, sizeof(ws));
		}
		if (!(sc_flags & SIFT_DYN_SC_UNIFORM_TAG))
			buf_write(&raw, &raw_len, &raw_cap, sc->tags, p->stats.nrows);
		if (sc->dominant_tag == SIFT_DYN_BOOL)
		{
			uint8	   *bv = palloc(Max(p->stats.nrows, 1));

			for (uint32 r = 0; r < p->stats.nrows; r++)
				bv[r] = sc->iv[r] != 0 ? 1 : 0;
			buf_write(&raw, &raw_len, &raw_cap, bv, p->stats.nrows);
			pfree(bv);
		}
		else if (sc->dominant_tag == SIFT_DYN_INT64)
		{
			if (sc_flags & SIFT_DYN_SC_INT8)
				DYN_WRITE_NARROW(int8, &raw, &raw_len, &raw_cap, sc->iv, p->stats.nrows);
			else if (sc_flags & SIFT_DYN_SC_INT32)
				DYN_WRITE_NARROW(int32, &raw, &raw_len, &raw_cap, sc->iv, p->stats.nrows);
			else
				buf_write(&raw, &raw_len, &raw_cap, sc->iv, (uint64) p->stats.nrows * sizeof(int64));
		}
		else if (sc->dominant_tag == SIFT_DYN_FLOAT64)
			buf_write(&raw, &raw_len, &raw_cap, sc->fv, (uint64) p->stats.nrows * sizeof(double));
		else
		{
			if (sc_flags & SIFT_DYN_SC_SOFF_U16)
				DYN_WRITE_NARROW(uint16, &raw, &raw_len, &raw_cap, sc->soff, p->stats.nrows);
			else if (sc_flags & SIFT_DYN_SC_SOFF_U32)
				DYN_WRITE_NARROW(uint32, &raw, &raw_len, &raw_cap, sc->soff, p->stats.nrows);
			else
				buf_write(&raw, &raw_len, &raw_cap, sc->soff, (uint64) p->stats.nrows * sizeof(uint64));

			if (sc_flags & SIFT_DYN_SC_SLEN_U8)
				DYN_WRITE_NARROW(uint8, &raw, &raw_len, &raw_cap, sc->slen, p->stats.nrows);
			else if (sc_flags & SIFT_DYN_SC_SLEN_U16)
				DYN_WRITE_NARROW(uint16, &raw, &raw_len, &raw_cap, sc->slen, p->stats.nrows);
			else
				buf_write(&raw, &raw_len, &raw_cap, sc->slen, (uint64) p->stats.nrows * sizeof(uint32));
		}
		buf_write(&raw, &raw_len, &raw_cap, sc->variants, (uint64) sc->nvariants * sizeof(DynVariantSlot));
		buf_write(&raw, &raw_len, &raw_cap, sc->zones, (uint64) p->stats.ngranules * sizeof(SiftDynZone));
	}

	if (raw_len >= SIFT_DYN_COMPRESS_MIN)
	{
		int			alg = sift_colz_available(SIFT_CC_ALG_ZSTD) ? SIFT_CC_ALG_ZSTD
			: (sift_colz_available(SIFT_CC_ALG_LZ4) ? SIFT_CC_ALG_LZ4 : 0);

		if (alg != 0)
		{
			Size		bound = sift_colz_bound(alg, (Size) raw_len);

			if (bound > 0 && bound <= MaxAllocSize - sizeof(DynWireHdr) - sizeof(uint64))
			{
				char	   *out = MemoryContextAlloc(CurrentMemoryContext, sizeof(DynWireHdr) + sizeof(uint64) + bound);
				Size		clen = sift_colz_compress(alg, alg == SIFT_CC_ALG_ZSTD ? 1 : 0,
													  raw, (Size) raw_len,
													  out + sizeof(DynWireHdr) + sizeof(uint64), bound);

				if (clen > 0 && clen + sizeof(uint64) < raw_len)
				{
					uint64		total = sizeof(DynWireHdr) + sizeof(uint64) + (uint64) clen;

					hdr.flags = flags | (alg == SIFT_CC_ALG_ZSTD ? SIFT_DYN_WIRE_ZSTD : SIFT_DYN_WIRE_LZ4);
					memcpy(out + sizeof(DynWireHdr), &raw_len, sizeof(uint64));
					hdr.crc32c = dyn_crc32c(out + sizeof(DynWireHdr), total - sizeof(DynWireHdr));
					memcpy(out, &hdr, sizeof(DynWireHdr));
					if (raw != NULL)
						pfree(raw);
					*len_out = total;
					return out;
				}
				pfree(out);
			}
		}
	}

	{
		uint64		total = sizeof(DynWireHdr) + raw_len;
		char	   *out = MemoryContextAlloc(CurrentMemoryContext, (Size) total);

		hdr.flags = flags;
		if (raw_len > 0)
			memcpy(out + sizeof(DynWireHdr), raw, (Size) raw_len);
		hdr.crc32c = dyn_crc32c(out + sizeof(DynWireHdr), raw_len);
		memcpy(out, &hdr, sizeof(DynWireHdr));
		if (raw != NULL)
			pfree(raw);
		*len_out = total;
		return out;
	}
}

void *
sift_dyn_serialize(const SiftDynPart *p, uint64 *len_out)
{
	return dyn_serialize_impl(p, false, len_out);
}

void *
sift_dyn_serialize_zones(const SiftDynPart *p, uint64 *len_out)
{
	return dyn_serialize_impl(p, true, len_out);
}

static bool
buf_read(const char *src, uint64 total, uint64 *pos, void *dst, uint64 n)
{
	if (n > total - *pos)
		return false;
	if (n > 0)
		memcpy(dst, src + *pos, n);
	*pos += n;
	return true;
}

/* The next n bytes of src read into a new buffer, NULL when src ends before them */
static void *
buf_read_alloc(const char *src, uint64 total, uint64 *pos, uint64 n)
{
	void	   *dst = palloc(Max(n, 1));

	if (buf_read(src, total, pos, dst, n))
		return dst;
	pfree(dst);
	return NULL;
}

SiftDynPart *
sift_dyn_deserialize(const void *buf, uint64 len)
{
	const char *wire = buf;
	const char *src;
	uint64		src_len;
	char	   *decomp = NULL;
	uint64		pos = 0;
	DynWireHdr	hdr;
	MemoryContext cx,
				old;
	SiftDynPart *p;

	if (len < sizeof(hdr))
		return NULL;
	memcpy(&hdr, wire, sizeof(hdr));
	if (hdr.magic != SIFT_DYN_MAGIC || hdr.version != SIFT_DYN_VERSION ||
		dyn_crc32c(wire + sizeof(hdr), len - sizeof(hdr)) != hdr.crc32c)
		return NULL;
	if (hdr.flags & (SIFT_DYN_WIRE_ZSTD | SIFT_DYN_WIRE_LZ4))
	{
		uint64		raw_len;
		int			alg = (hdr.flags & SIFT_DYN_WIRE_ZSTD) ? SIFT_CC_ALG_ZSTD : SIFT_CC_ALG_LZ4;

		if (len - sizeof(hdr) < sizeof(uint64))
			return NULL;
		sift_colz_require(alg, "dynamic jsonb section");
		memcpy(&raw_len, wire + sizeof(hdr), sizeof(uint64));
		if (raw_len > MaxAllocSize)
			return NULL;
		decomp = MemoryContextAlloc(CurrentMemoryContext, (Size) Max(raw_len, 1));
		if (raw_len > 0 &&
			!sift_colz_decompress(alg, wire + sizeof(hdr) + sizeof(uint64),
								  (Size) (len - sizeof(hdr) - sizeof(uint64)),
								  decomp, (Size) raw_len))
		{
			pfree(decomp);
			return NULL;
		}
		src = decomp;
		src_len = raw_len;
	}
	else
	{
		src = wire + sizeof(hdr);
		src_len = len - sizeof(hdr);
	}
	cx = AllocSetContextCreate(CurrentMemoryContext, "sift dyn jsonb loaded", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(cx);
	p = palloc0(sizeof(SiftDynPart));
	p->cx = cx;
	p->granule_rows = hdr.granule_rows;
	p->blob_threshold = hdr.blob_threshold;
	p->jsonb_att = hdr.jsonb_att;
	p->nsubcols = hdr.nsubcols;
	p->key_names_len = hdr.key_names_len;
	p->str_arena_len = hdr.str_arena_len;
	p->blob_arena_len = hdr.blob_arena_len;
	p->n_res_entries = hdr.n_res_entries;
	p->stats = (SiftDynStats) {
		.nrows = hdr.nrows, .ngranules = hdr.ngranules, .n_distinct_keys = hdr.n_distinct_keys,
		.n_subcols = hdr.nsubcols, .raw_input_bytes = hdr.raw_input_bytes,
		.subcol_bytes = hdr.str_arena_len + hdr.blob_arena_len,
		.blob_bytes = hdr.blob_arena_len, .mixed_type_subcols = hdr.mixed_type_subcols,
		.blob_values = hdr.blob_values
	};
	if (hdr.key_names_len > 0)
	{
		p->key_names = MemoryContextAlloc(cx, (Size) hdr.key_names_len);
		if (!buf_read(src, src_len, &pos, p->key_names, hdr.key_names_len))
			goto fail;
	}
	if (hdr.str_arena_len > 0)
	{
		p->str_arena = MemoryContextAlloc(cx, (Size) hdr.str_arena_len);
		if (!buf_read(src, src_len, &pos, p->str_arena, hdr.str_arena_len))
			goto fail;
	}
	if (hdr.blob_arena_len > 0)
	{
		p->blob_arena = MemoryContextAlloc(cx, (Size) hdr.blob_arena_len);
		if (!buf_read(src, src_len, &pos, p->blob_arena, hdr.blob_arena_len))
			goto fail;
	}
	if (!(hdr.flags & SIFT_DYN_WIRE_ZONES_ONLY))
	{
		p->res_row_off = palloc0((Size) (hdr.nrows + 1) * sizeof(uint64));
		if (!(hdr.flags & SIFT_DYN_WIRE_COMPACT_RES))
		{
			if (!buf_read(src, src_len, &pos, p->res_row_off, (uint64) (hdr.nrows + 1) * sizeof(uint64)))
				goto fail;
		}
		if (hdr.n_res_entries > 0)
		{
			p->res_entries = MemoryContextAlloc(cx, (Size) (hdr.n_res_entries * sizeof(DynResEntry)));
			if (!buf_read(src, src_len, &pos, p->res_entries, hdr.n_res_entries * sizeof(DynResEntry)))
				goto fail;
			for (uint64 i = 0; i < hdr.n_res_entries; i++)
			{
				const DynResEntry *re = &p->res_entries[i];

				p->stats.residual_bytes += re->key_len + (re->tag >= SIFT_DYN_STRING ? re->v.s.len : 8);
			}
		}
	}
	if (hdr.nsubcols > 0)
	{
		const bool	zones_only = (hdr.flags & SIFT_DYN_WIRE_ZONES_ONLY) != 0;

		p->subcols = palloc0((Size) hdr.nsubcols * sizeof(DynSubcol));
		for (uint32 s = 0; s < hdr.nsubcols; s++)
		{
			DynSubcol  *sc = &p->subcols[s];
			DynWireSubcol ws;

			if (!buf_read(src, src_len, &pos, &ws, sizeof(ws)))
				goto fail;
			sc->name_off = ws.name_off;
			sc->name_len = ws.name_len;
			sc->dominant_tag = ws.dominant_tag;
			sc->type_mask = ws.type_mask;
			sc->nvariants = ws.nvariants;
			if (zones_only)
			{
				sc->zones = palloc((Size) Max(hdr.ngranules, 1) * sizeof(SiftDynZone));
				if (!buf_read(src, src_len, &pos, sc->zones, (uint64) hdr.ngranules * sizeof(SiftDynZone)))
					goto fail;
				continue;
			}
			sc->tags = palloc(Max(hdr.nrows, 1));
			if (ws.sc_flags & SIFT_DYN_SC_UNIFORM_TAG)
				memset(sc->tags, sc->dominant_tag, hdr.nrows);
			else if (!buf_read(src, src_len, &pos, sc->tags, hdr.nrows))
				goto fail;
			if (sc->dominant_tag == SIFT_DYN_BOOL && (hdr.flags & SIFT_DYN_WIRE_COMPACT_BOOL))
			{
				uint8	   *bv = buf_read_alloc(src, src_len, &pos, hdr.nrows);

				if (bv == NULL)
					goto fail;
				sc->iv = palloc((Size) Max(hdr.nrows, 1) * sizeof(int64));
				for (uint32 r = 0; r < hdr.nrows; r++)
					sc->iv[r] = bv[r] != 0 ? 1 : 0;
				pfree(bv);
			}
			else if (sc->dominant_tag == SIFT_DYN_INT64 && (ws.sc_flags & SIFT_DYN_SC_INT8))
			{
				int8	   *v8 = buf_read_alloc(src, src_len, &pos, hdr.nrows);

				if (v8 == NULL)
					goto fail;
				sc->iv = palloc((Size) Max(hdr.nrows, 1) * sizeof(int64));
				for (uint32 r = 0; r < hdr.nrows; r++)
					sc->iv[r] = v8[r];
				pfree(v8);
			}
			else if (sc->dominant_tag == SIFT_DYN_INT64 && (ws.sc_flags & SIFT_DYN_SC_INT32))
			{
				int32	   *v32 = buf_read_alloc(src, src_len, &pos, (uint64) hdr.nrows * sizeof(int32));

				if (v32 == NULL)
					goto fail;
				sc->iv = palloc((Size) Max(hdr.nrows, 1) * sizeof(int64));
				for (uint32 r = 0; r < hdr.nrows; r++)
					sc->iv[r] = v32[r];
				pfree(v32);
			}
			else if (sc->dominant_tag == SIFT_DYN_INT64 || sc->dominant_tag == SIFT_DYN_BOOL)
			{
				sc->iv = palloc((Size) Max(hdr.nrows, 1) * sizeof(int64));
				if (!buf_read(src, src_len, &pos, sc->iv, (uint64) hdr.nrows * sizeof(int64)))
					goto fail;
			}
			else if (sc->dominant_tag == SIFT_DYN_FLOAT64)
			{
				sc->fv = palloc((Size) Max(hdr.nrows, 1) * sizeof(double));
				if (!buf_read(src, src_len, &pos, sc->fv, (uint64) hdr.nrows * sizeof(double)))
					goto fail;
			}
			else
			{
				sc->soff = palloc((Size) Max(hdr.nrows, 1) * sizeof(uint64));
				sc->slen = palloc((Size) Max(hdr.nrows, 1) * sizeof(uint32));
				if (ws.sc_flags & SIFT_DYN_SC_SOFF_U16)
				{
					uint16	   *o16 = buf_read_alloc(src, src_len, &pos, (uint64) hdr.nrows * sizeof(uint16));

					if (o16 == NULL)
						goto fail;
					for (uint32 r = 0; r < hdr.nrows; r++)
						sc->soff[r] = o16[r];
					pfree(o16);
				}
				else if (ws.sc_flags & SIFT_DYN_SC_SOFF_U32)
				{
					uint32	   *o32 = buf_read_alloc(src, src_len, &pos, (uint64) hdr.nrows * sizeof(uint32));

					if (o32 == NULL)
						goto fail;
					for (uint32 r = 0; r < hdr.nrows; r++)
						sc->soff[r] = o32[r];
					pfree(o32);
				}
				else if (!buf_read(src, src_len, &pos, sc->soff, (uint64) hdr.nrows * sizeof(uint64)))
					goto fail;

				if (ws.sc_flags & SIFT_DYN_SC_SLEN_U8)
				{
					uint8	   *l8 = buf_read_alloc(src, src_len, &pos, hdr.nrows);

					if (l8 == NULL)
						goto fail;
					for (uint32 r = 0; r < hdr.nrows; r++)
						sc->slen[r] = l8[r];
					pfree(l8);
				}
				else if (ws.sc_flags & SIFT_DYN_SC_SLEN_U16)
				{
					uint16	   *l16 = buf_read_alloc(src, src_len, &pos, (uint64) hdr.nrows * sizeof(uint16));

					if (l16 == NULL)
						goto fail;
					for (uint32 r = 0; r < hdr.nrows; r++)
						sc->slen[r] = l16[r];
					pfree(l16);
				}
				else if (!buf_read(src, src_len, &pos, sc->slen, (uint64) hdr.nrows * sizeof(uint32)))
					goto fail;
			}
			if (sc->nvariants > 0)
			{
				sc->variants = palloc((Size) sc->nvariants * sizeof(DynVariantSlot));
				if (!buf_read(src, src_len, &pos, sc->variants, (uint64) sc->nvariants * sizeof(DynVariantSlot)))
					goto fail;
			}
			if (hdr.ngranules > 0)
			{
				sc->zones = palloc((Size) hdr.ngranules * sizeof(SiftDynZone));
				if (!buf_read(src, src_len, &pos, sc->zones, (uint64) hdr.ngranules * sizeof(SiftDynZone)))
					goto fail;
			}
		}
	}
	MemoryContextSwitchTo(old);
	if (decomp != NULL)
		pfree(decomp);
	return p;

fail:
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	if (decomp != NULL)
		pfree(decomp);
	return NULL;
}
