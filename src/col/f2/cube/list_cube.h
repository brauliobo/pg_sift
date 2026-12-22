/*
 * col/f2/cube/list_cube.h - Format 2.5 SEC_SCOPE_LIST_CUBE (0x0425):
 * per-scope-key, per-month dictionary-coded unnest + element_enum cube.
 * Portable (core/host.h only).
 */
#ifndef SIFT_SCOPE_CUBE_LIST_CUBE_H
#define SIFT_SCOPE_CUBE_LIST_CUBE_H

#include "core/host.h"

#define SIFT_SLC_MAGIC			0x534C4331U
#define SIFT_SLC_VER			1U
#define SIFT_SLC_MAX_GROUPS		4
#define SIFT_SLC_MAX_STR		3
#define SIFT_SLC_MAX_VAL		2
#define SIFT_SLC_MAX_STRINGS	65536U
#define SIFT_SLC_MAX_CELLS		262144U
#define SIFT_SLC_KEY_LZ4		1U

typedef struct SiftScopeListCubeGroup
{
	uint16		parent_leaf;
	uint8		nstr;
	uint8		nval;
	uint8		complete;
	uint8		pad[3];
	uint16		str_leaf[SIFT_SLC_MAX_STR];
	uint16		val_leaf[SIFT_SLC_MAX_VAL];
	uint8		val_is_float[SIFT_SLC_MAX_VAL];
	uint8		pad2[2];
} SiftScopeListCubeGroup;

typedef struct SiftScopeListCubeHdr
{
	uint32		magic;
	uint16		version;
	uint16		ngroups;
	uint32		nkeys;
	uint32		nstrings;
	uint32		flags;
	uint32		pad;
	uint64		groups_off;
	uint64		dict_off;
	uint64		dict_bytes;
	uint64		key_dir_off;
	uint64		payload_off;
} SiftScopeListCubeHdr;

typedef struct SiftScopeListCubeKeyEntry
{
	int64		scope_key;
	uint64		off;
	uint32		comp_len;
	uint32		raw_len;
	uint32		ncells;
	uint32		flags;
} SiftScopeListCubeKeyEntry;

typedef struct SiftScopeListCubeCell
{
	uint8		group_idx;
	uint8		pad[3];
	int32		month;
	int32		str_id[SIFT_SLC_MAX_STR];
	uint64		elem_count;
	uint64		val_count[SIFT_SLC_MAX_VAL];
	double		val_sum[SIFT_SLC_MAX_VAL];
	double		val_min[SIFT_SLC_MAX_VAL];
	double		val_max[SIFT_SLC_MAX_VAL];
} SiftScopeListCubeCell;

struct SiftScopeMeta;
struct SiftScopeSection;
typedef struct SiftScopeListCubeBuilder SiftScopeListCubeBuilder;

extern SiftScopeListCubeBuilder *sift_slc_builder_new(const SiftScopeListCubeGroup *groups, uint16 ngroups);
extern void sift_slc_builder_free(SiftScopeListCubeBuilder *b);
extern void sift_slc_builder_invalidate(SiftScopeListCubeBuilder *b, uint8 group_idx);
extern void sift_slc_builder_add(SiftScopeListCubeBuilder *b, uint8 group_idx, int64 scope_key, int32 month,
								 const char *const *strs, const uint32 *str_lens, const bool *str_nulls,
								 const double *vals, const bool *val_nulls);
extern bool sift_slc_builder_finish(SiftScopeListCubeBuilder *b, StringInfo out);

extern bool sift_slc_merge(const struct SiftScopeMeta *const *src, uint32 nsrc, StringInfo out);
extern bool sift_slc_read_header(const struct SiftScopeSection *sec, SiftScopeListCubeHdr *hdr,
								 SiftScopeListCubeGroup *groups);
extern bool sift_slc_read_dict(const struct SiftScopeSection *sec, const SiftScopeListCubeHdr *hdr,
							   uint32 **offs_out, char **data_out);
extern bool sift_slc_read_key(const struct SiftScopeSection *sec, const SiftScopeListCubeHdr *hdr,
							  int64 scope_key, SiftScopeListCubeCell **cells_out, uint32 *ncells_out);
extern void sift_slc_rehash_slots(uint32 **slots, uint32 *nslots, uint32 n,
								  uint32 (*hash_fn) (const void *ctx, uint32 idx), const void *ctx);
extern int32 sift_slc_probe_slot(const uint32 *slots, uint32 nslots, uint32 hash,
								 bool (*eq_fn) (const void *ctx, uint32 idx, const void *key),
								 const void *ctx, const void *key, uint32 *pos_out);

#endif
