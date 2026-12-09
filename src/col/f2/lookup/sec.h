#ifndef SIFT_DERIVED_LIST_SEC_H
#define SIFT_DERIVED_LIST_SEC_H

#include "col/pg.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"

#define SIFT_DERIVED_MAGIC UINT32_C(0x54534c44)
#define SIFT_DERIVED_VERSION 1
#define SIFT_DERIVED_LIST_BYPASS_ONLY UINT16_C(1)

/*
 * DLST v1: offsets are relative to this header. The optional predicate is SQL
 * text without a terminator. A dictionary is a uint32 string count followed
 * by count + 1 uint32 offsets into its concatenated, bytewise-sorted strings.
 * The embedded PAG2 uses ordinary part leaves except for its derived dims.
 */
typedef struct SiftDerivedListHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	Oid			entity_relid, entity_jrnl_oid;
	RelFileLocator entity_rel_loc, entity_jrnl_loc;
	SiftConnStamp entity_stamp;
	Oid			lookup_relid, lookup_jrnl_oid;
	RelFileLocator lookup_rel_loc, lookup_jrnl_loc;
	SiftConnStamp lookup_stamp;
	int16		fk_leaf, list_group1, bypass_leaf;
	uint16		n_out;
	int16		raw_key_leaf[2];
	AttrNumber	out_attnum[2];
	AttrNumber	entity_pk_attnum, entity_attr_attnum, lk_attr_attnum, lk_key_attnum[2];
	uint32		where_str_off, where_str_len;
	uint32		dict_off[2], dict_len[2];
	uint32		preagg_off, preagg_len;
} SiftDerivedListHdr;

StaticAssertDecl(sizeof(SiftDerivedListHdr) == 168, "SiftDerivedListHdr must be 168 bytes");

typedef struct SiftDerivedListPart
{
	MemoryContext cx;
	Relation    source;
	SiftDerivedListHdr hdr;
	SiftPartDict dict[2];
	SiftPreaggPart *preagg;
	char	   *where;
} SiftDerivedListPart;

extern SiftDerivedListPart *sift_derived_list_open(Relation rel, const SiftPart *part);
extern void sift_derived_list_close(SiftDerivedListPart *dlp);
extern bool sift_derived_list_mvcc_ok(const SiftDerivedListPart *dlp, Snapshot snap);
extern void sift_derived_list_unlock(const SiftDerivedListPart *dlp);
extern const SiftPartDict *sift_derived_list_dict(const SiftDerivedListPart *dlp, int out_idx);
extern const char *sift_derived_list_decode(const void *section, uint64 len, int ncols, SiftDerivedListHdr *h, SiftPartDict *dict);

#endif
