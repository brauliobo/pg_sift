/*
 * col/shred/dyn_int.h - internal structs shared between dyn.c and dyn_io.c.
 */
#ifndef SIFT_SHRED_DYN_INT_H
#define SIFT_SHRED_DYN_INT_H

#include "col/shred/dyn.h"
#include "core/hash.h"

typedef struct DynVariantSlot
{
	uint32		row;
	uint8		tag;
	uint8		b;
	uint16		pad;
	union
	{
		int64		i;
		double		f;
		struct
		{
			uint64		off;
			uint32		len;
		}			s;
	}			v;
} DynVariantSlot;

typedef struct DynResEntry
{
	uint32		key_off;
	uint32		key_len;
	uint8		tag;
	uint8		b;
	uint16		pad;
	union
	{
		int64		i;
		double		f;
		struct
		{
			uint64		off;
			uint32		len;
		}			s;
	}			v;
} DynResEntry;

typedef struct DynSubcol
{
	uint32		name_off;
	uint32		name_len;
	uint8		dominant_tag;
	uint16		type_mask;
	uint8	   *tags;
	int64	   *iv;
	double	   *fv;
	uint64	   *soff;
	uint32	   *slen;
	DynVariantSlot *variants;
	uint32		nvariants;
	SiftDynZone *zones;
} DynSubcol;

struct SiftDynPart
{
	MemoryContext cx;
	SiftDynStats stats;
	uint32		granule_rows;
	uint32		blob_threshold;
	int16		jsonb_att;

	char	   *key_names;
	uint64		key_names_len;
	DynSubcol  *subcols;
	uint32		nsubcols;

	char	   *str_arena;
	uint64		str_arena_len;
	char	   *blob_arena;
	uint64		blob_arena_len;

	uint64	   *res_row_off;
	DynResEntry *res_entries;
	uint64		n_res_entries;
};

static inline uint64
dyn_bloom_i64(int64 v)
{
	uint64		h = sift_fmix64((uint64) v ^ UINT64CONST(0x9E3779B97F4A7C15));

	return (UINT64CONST(1) << (h & 63)) | (UINT64CONST(1) << ((h >> 6) & 63));
}

static inline uint64
dyn_bloom_str(const char *s, uint32 len)
{
	uint64		h = UINT64CONST(14695981039346656037);

	for (uint32 i = 0; i < len; i++)
	{
		h ^= (uint8) s[i];
		h *= UINT64CONST(1099511628211);
	}
	h = sift_fmix64(h);
	return (UINT64CONST(1) << (h & 63)) | (UINT64CONST(1) << ((h >> 6) & 63));
}

#endif							/* SIFT_SHRED_DYN_INT_H */
