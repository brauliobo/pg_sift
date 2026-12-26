#ifndef SIFT_F2_SCOPE_MEMBERS_H
#define SIFT_F2_SCOPE_MEMBERS_H

#include "col/scope/scope.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/store/ops.h"

typedef struct SiftF2MemberRow
{
	int64		id;
	uint32		group;
	uint32		weight;
} SiftF2MemberRow;

typedef struct SiftF2MemberRead
{
	SiftMemTracker mem;
	SiftScopeMembers *out;
	const int64 *keys;
	uint32		nkeys;
	SiftSpool  *rows;
	SiftF2MemberRow last;
	uint32		total;
	uint32		limit;
	SiftKeyMap *map;
	bool		by_key;
	int64		key;
} SiftF2MemberRead;

extern void sift_f2s_read_members(SiftF2MemberRead *r, Relation heap, Relation index, const SiftScopeSpec *spec, Snapshot snap, SiftKeyMap *km);

#endif
