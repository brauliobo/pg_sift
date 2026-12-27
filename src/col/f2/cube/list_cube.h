#ifndef SIFT_SCOPE_CUBE_LIST_CUBE_H
#define SIFT_SCOPE_CUBE_LIST_CUBE_H

#include "core/host.h"
#include "col/f2/cube/meta.h"

#define SIFT_SLC_MAX_STR		3
#define SIFT_SLC_MAX_VAL		2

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

extern bool sift_slc_merge(const struct SiftScopeMeta *const *src, uint32 nsrc, StringInfo out);
extern bool sift_slc_read_header(const struct SiftScopeSection *sec, SiftScopeListCubeHdr *hdr,
								 SiftScopeListCubeGroup *groups);
extern bool sift_slc_read_dict(const struct SiftScopeSection *sec, const SiftScopeListCubeHdr *hdr,
							   uint32 **offs_out, char **data_out);
extern bool sift_slc_read_key(const struct SiftScopeSection *sec, const SiftScopeListCubeHdr *hdr,
							  int64 scope_key, SiftScopeListCubeCell **cells_out, uint32 *ncells_out);

#define SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS	2048U
#define SIFT_SCOPE_DUE_PAIR_EDITS			1024U

/* How a read is served: the summary as it is, or with the rows it lacks or counts too many (slabs, parts it does not name, deletes, inserters not settled) and the pair edits of the journal overlaid */
typedef enum SiftScopeServeMode
{
	SIFT_SERVE_CLEAN_CUBE,
	SIFT_SERVE_DELTA_CUBE
} SiftScopeServeMode;

typedef struct SiftScopeReadMask
{
	uint32		n;				/* the granules of the summary; a granule at n or past it is one the summary does not know: it is read */
	uint64	   *want;
	uint64		kept;			/* granules with want set */
} SiftScopeReadMask;

#endif	/* SIFT_SCOPE_CUBE_LIST_CUBE_H */
