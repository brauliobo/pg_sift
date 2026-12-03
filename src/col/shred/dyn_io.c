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

const char *
sift_dyn_subcol_name(const SiftDynPart *p, int subcol, uint32 *len_out)
{
	if (subcol < 0 || (uint32) subcol >= p->nsubcols)
		return NULL;
	if (len_out != NULL)
		*len_out = p->subcols[subcol].name_len;
	return p->key_names + p->subcols[subcol].name_off;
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
	uint8		tag = sc->tags[row];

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
		else if (tag == SIFT_DYN_STRING)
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

typedef struct DynWireHdr
{
	uint32		magic;
	uint16		version;
	uint16		pad;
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
	uint32		pad2;
} DynWireHdr;

typedef struct DynWireSubcol
{
	uint32		name_off;
	uint32		name_len;
	uint8		dominant_tag;
	uint8		pad;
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

void *
sift_dyn_serialize(const SiftDynPart *p, uint64 *len_out)
{
	char	   *buf = NULL;
	uint64		len = 0,
				cap = 0;
	DynWireHdr	hdr = {
		.magic = SIFT_DYN_MAGIC, .version = SIFT_DYN_VERSION, .nrows = p->stats.nrows,
		.ngranules = p->stats.ngranules, .granule_rows = p->granule_rows, .blob_threshold = p->blob_threshold,
		.nsubcols = p->nsubcols, .n_distinct_keys = p->stats.n_distinct_keys,
		.key_names_len = p->key_names_len, .str_arena_len = p->str_arena_len,
		.blob_arena_len = p->blob_arena_len, .n_res_entries = p->n_res_entries,
		.raw_input_bytes = p->stats.raw_input_bytes, .mixed_type_subcols = p->stats.mixed_type_subcols,
		.blob_values = p->stats.blob_values
	};

	buf_write(&buf, &len, &cap, &hdr, sizeof(hdr));
	buf_write(&buf, &len, &cap, p->key_names, p->key_names_len);
	buf_write(&buf, &len, &cap, p->str_arena, p->str_arena_len);
	buf_write(&buf, &len, &cap, p->blob_arena, p->blob_arena_len);
	buf_write(&buf, &len, &cap, p->res_row_off, (uint64) (p->stats.nrows + 1) * sizeof(uint64));
	buf_write(&buf, &len, &cap, p->res_entries, p->n_res_entries * sizeof(DynResEntry));
	for (uint32 s = 0; s < p->nsubcols; s++)
	{
		const DynSubcol *sc = &p->subcols[s];
		DynWireSubcol ws = {sc->name_off, sc->name_len, sc->dominant_tag, 0, sc->type_mask, sc->nvariants};

		buf_write(&buf, &len, &cap, &ws, sizeof(ws));
		buf_write(&buf, &len, &cap, sc->tags, p->stats.nrows);
		if (sc->dominant_tag == SIFT_DYN_INT64 || sc->dominant_tag == SIFT_DYN_BOOL)
			buf_write(&buf, &len, &cap, sc->iv, (uint64) p->stats.nrows * sizeof(int64));
		else if (sc->dominant_tag == SIFT_DYN_FLOAT64)
			buf_write(&buf, &len, &cap, sc->fv, (uint64) p->stats.nrows * sizeof(double));
		else
		{
			buf_write(&buf, &len, &cap, sc->soff, (uint64) p->stats.nrows * sizeof(uint64));
			buf_write(&buf, &len, &cap, sc->slen, (uint64) p->stats.nrows * sizeof(uint32));
		}
		buf_write(&buf, &len, &cap, sc->variants, (uint64) sc->nvariants * sizeof(DynVariantSlot));
		buf_write(&buf, &len, &cap, sc->zones, (uint64) p->stats.ngranules * sizeof(SiftDynZone));
	}
	((DynWireHdr *) buf)->crc32c = dyn_crc32c(buf + sizeof(DynWireHdr), len - sizeof(DynWireHdr));
	*len_out = len;
	return buf;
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

SiftDynPart *
sift_dyn_deserialize(const void *buf, uint64 len)
{
	const char *src = buf;
	uint64		pos = 0;
	DynWireHdr	hdr;
	MemoryContext cx,
				old;
	SiftDynPart *p;

	if (len < sizeof(hdr))
		return NULL;
	memcpy(&hdr, src, sizeof(hdr));
	pos = sizeof(hdr);
	if (hdr.magic != SIFT_DYN_MAGIC || hdr.version != SIFT_DYN_VERSION ||
		dyn_crc32c(src + sizeof(hdr), len - sizeof(hdr)) != hdr.crc32c)
		return NULL;
	cx = AllocSetContextCreate(CurrentMemoryContext, "sift dyn jsonb loaded", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(cx);
	p = palloc0(sizeof(SiftDynPart));
	p->cx = cx;
	p->granule_rows = hdr.granule_rows;
	p->blob_threshold = hdr.blob_threshold;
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
		if (!buf_read(src, len, &pos, p->key_names, hdr.key_names_len))
			goto fail;
	}
	if (hdr.str_arena_len > 0)
	{
		p->str_arena = MemoryContextAlloc(cx, (Size) hdr.str_arena_len);
		if (!buf_read(src, len, &pos, p->str_arena, hdr.str_arena_len))
			goto fail;
	}
	if (hdr.blob_arena_len > 0)
	{
		p->blob_arena = MemoryContextAlloc(cx, (Size) hdr.blob_arena_len);
		if (!buf_read(src, len, &pos, p->blob_arena, hdr.blob_arena_len))
			goto fail;
	}
	p->res_row_off = palloc((Size) (hdr.nrows + 1) * sizeof(uint64));
	if (!buf_read(src, len, &pos, p->res_row_off, (uint64) (hdr.nrows + 1) * sizeof(uint64)))
		goto fail;
	if (hdr.n_res_entries > 0)
	{
		p->res_entries = MemoryContextAlloc(cx, (Size) (hdr.n_res_entries * sizeof(DynResEntry)));
		if (!buf_read(src, len, &pos, p->res_entries, hdr.n_res_entries * sizeof(DynResEntry)))
			goto fail;
		for (uint64 i = 0; i < hdr.n_res_entries; i++)
		{
			const DynResEntry *re = &p->res_entries[i];

			p->stats.residual_bytes += re->key_len + (re->tag >= SIFT_DYN_STRING ? re->v.s.len : 8);
		}
	}
	if (hdr.nsubcols > 0)
	{
		p->subcols = palloc0((Size) hdr.nsubcols * sizeof(DynSubcol));
		for (uint32 s = 0; s < hdr.nsubcols; s++)
		{
			DynSubcol  *sc = &p->subcols[s];
			DynWireSubcol ws;

			if (!buf_read(src, len, &pos, &ws, sizeof(ws)))
				goto fail;
			sc->name_off = ws.name_off;
			sc->name_len = ws.name_len;
			sc->dominant_tag = ws.dominant_tag;
			sc->type_mask = ws.type_mask;
			sc->nvariants = ws.nvariants;
			sc->tags = palloc(Max(hdr.nrows, 1));
			if (!buf_read(src, len, &pos, sc->tags, hdr.nrows))
				goto fail;
			if (sc->dominant_tag == SIFT_DYN_INT64 || sc->dominant_tag == SIFT_DYN_BOOL)
			{
				sc->iv = palloc((Size) Max(hdr.nrows, 1) * sizeof(int64));
				if (!buf_read(src, len, &pos, sc->iv, (uint64) hdr.nrows * sizeof(int64)))
					goto fail;
			}
			else if (sc->dominant_tag == SIFT_DYN_FLOAT64)
			{
				sc->fv = palloc((Size) Max(hdr.nrows, 1) * sizeof(double));
				if (!buf_read(src, len, &pos, sc->fv, (uint64) hdr.nrows * sizeof(double)))
					goto fail;
			}
			else
			{
				sc->soff = palloc((Size) Max(hdr.nrows, 1) * sizeof(uint64));
				sc->slen = palloc((Size) Max(hdr.nrows, 1) * sizeof(uint32));
				if (!buf_read(src, len, &pos, sc->soff, (uint64) hdr.nrows * sizeof(uint64)) ||
					!buf_read(src, len, &pos, sc->slen, (uint64) hdr.nrows * sizeof(uint32)))
					goto fail;
			}
			if (sc->nvariants > 0)
			{
				sc->variants = palloc((Size) sc->nvariants * sizeof(DynVariantSlot));
				if (!buf_read(src, len, &pos, sc->variants, (uint64) sc->nvariants * sizeof(DynVariantSlot)))
					goto fail;
			}
			if (hdr.ngranules > 0)
			{
				sc->zones = palloc((Size) hdr.ngranules * sizeof(SiftDynZone));
				if (!buf_read(src, len, &pos, sc->zones, (uint64) hdr.ngranules * sizeof(SiftDynZone)))
					goto fail;
			}
		}
	}
	MemoryContextSwitchTo(old);
	return p;

fail:
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return NULL;
}
