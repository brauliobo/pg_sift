/*
 * cube.h - what the C tests of scope cubes call in Rust: rust/crates/sift-pg-f2-scope-maint/src/cube/test_harness/c_tests.rs, which only a testing build has.
 */
#ifndef TEST_COMMON_CUBE_H
#define TEST_COMMON_CUBE_H

#include "postgres.h"

#include "col/f2/del/pend.h"
#include "col/f2/cube/int.h"

typedef struct MemberNote
{
	uint64		part_id;
	int64		member;
	uint32		gidx;
} MemberNote;

extern void (*const sift_vtbl_cube_c_tests[])(void);

#define sift_test_scope_walk ((void (*)(const void *bytes, uint32 len)) sift_vtbl_cube_c_tests[0])
#define sift_test_dayblocks_read ((void (*)(uint32 kind, const void *bytes, uint32 len)) sift_vtbl_cube_c_tests[1])
#define sift_test_entity_months_merge ((void (*)(const void *bytes, uint32 len)) sift_vtbl_cube_c_tests[2])
#define sift_test_cube_read ((void (*)(const void *bytes, uint32 len)) sift_vtbl_cube_c_tests[3])
#define sift_test_seed ((void (*)(uint32 kind, StringInfo out)) sift_vtbl_cube_c_tests[4])
#define sift_test_months ((bool (*)(int32 n)) sift_vtbl_cube_c_tests[5])
#define sift_test_cube ((bool (*)(uint32 n, const int64 *keys, const int64 *values)) sift_vtbl_cube_c_tests[6])
#define sift_test_pool_init ((void (*)(SiftScopePool *pool, uint64 limit)) sift_vtbl_cube_c_tests[7])
#define sift_scpool_close ((void (*)(SiftScopePool *p)) sift_vtbl_cube_c_tests[8])
#define sift_test_mpost_build ((void (*)(const SiftScopePartMapEntry *parts, const uint64 *part_ids, uint32 nparts, const MemberNote *notes, uint32 nnotes, bool use_v2, SiftScopePool *pool, SiftScopeSection *section)) sift_vtbl_cube_c_tests[9])
#define sift_test_mpost_check ((bool (*)(const SiftScopeSection *section)) sift_vtbl_cube_c_tests[10])
#define sift_mpost_lookup_parts ((bool (*)(const SiftScopeMeta *old, const SiftScopePartMapEntry *parts, const uint64 *part_ids, uint32 nparts, const int64 *sorted_members, uint32 nmembers, bool *covered, SiftMpostHitCb cb, void *cb_arg)) sift_vtbl_cube_c_tests[11])
#define sift_mpost_merge_sources ((bool (*)(const SiftScopeMergeJob *job, SiftScopePool *out_pool, SiftScopeSection *out_sec)) sift_vtbl_cube_c_tests[12])
#define sift_mpost_refresh_merge ((bool (*)(const SiftScopeMeta *old, const SiftScopeMeta *fresh, const SiftRefreshJob *job, SiftScopePool *out_pool, SiftScopeSection *out_sec)) sift_vtbl_cube_c_tests[13])

#endif							/* TEST_COMMON_CUBE_H */
