#ifndef SIFT_COL_SCOPE_PROBE_H
#define SIFT_COL_SCOPE_PROBE_H

#include "col/f2/cube/meta.h"

typedef struct SiftScopeMemberSpan
{
	int64		id;
	uint64		first;
	uint64		end;
} SiftScopeMemberSpan;

struct SiftScopePairProbe
{
	void	   *arg;
#ifdef SIFT_TESTING
	uint64		lookups;
	bool		quiet;
#endif
	uint32		(*lower_bound) (void *arg, int64 member);
	SiftScopeMemberSpan (*member_at) (void *arg, uint32 pos);
	int64		(*key_at) (void *arg, uint32 pos);
	uint32		(*ordinal_at) (void *arg, uint64 pos);
	void		(*close) (void *arg);
	bool		(*lookup_member) (void *arg, int64 member, uint64 *first, uint64 *end);
	bool		(*range_hits) (void *arg, int64 lo, int64 hi);
	void		(*write_pck2) (void *arg, SiftScopeWrite *out);
	SiftScopePairMap *(*materialize) (void *arg);
	void		(*scan_range) (void *arg, int64 lo, int64 hi,
							   void (*cb) (void *ctx, int64 member, int64 key), void *ctx);
	uint32		nsingle;
	bool		repeat;
	bool		has_multi;
	bool		lazy_keys;
	int64		first_multi;
};

extern SiftScopePairMap *sift_spm_probed_subset(const SiftScopePairMap *pm, const int64 *keys, uint32 nkeys);
extern uint32 sift_spm_member_lower_bound(const SiftScopePairMap *pm, int64 member);
extern SiftScopeMemberSpan sift_spm_member_at(const SiftScopePairMap *pm, uint32 pos);
extern uint32 sift_spm_ordinal_at(const SiftScopePairMap *pm, uint64 pos);
extern bool sift_spm_has_repeat(const SiftScopePairMap *pm);

#endif
