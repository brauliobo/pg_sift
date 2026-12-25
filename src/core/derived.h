#ifndef SIFT_CORE_DERIVED_H
#define SIFT_CORE_DERIVED_H

#include "core/maint/sched.h"

struct MaintainResult;
struct SiftCheck;
struct StatusRow;
struct SiftColMetaPageData;
struct SiftPartDesc;

/* What a base write hands its derived indexes: changed rows of an L0 part, a newly published immutable L0 part, a changed compressed part */
typedef enum SiftBaseChange
{
	SIFT_BASE_L0_ROWS = 1,
	SIFT_BASE_L0_PUBLISHED = 2,
	SIFT_BASE_COMPRESSED = 4,
	SIFT_BASE_REBUILT = 8,
} SiftBaseChange;

typedef void (*SiftDerivedPartFn)(Relation rel, uint64 part_id, const struct SiftPartDesc *part, void *arg);

extern int sift_derived_inspect_parts(Relation index, const struct SiftColMetaPageData *meta, SiftDerivedPartFn visit, void *arg);

extern bool sift_am_oid_is_derived(Oid am);
extern bool sift_derived_predicate_ok(List *predicate, bool require_leakproof);
extern void sift_derived_check(struct SiftCheck *ck, Oid indexoid);
extern Oid sift_derived_base_oid(Relation heap, Oid indexoid);
extern Oid sift_derived_plan_base_oid(Relation heap, Oid indexoid);
extern void sift_derived_status(struct StatusRow *row, Relation heap, Relation base, Relation index);
extern bool sift_maintenance_option(const char *name);
extern void sift_derived_alter_options(Relation heap, Relation index, bool rebind, bool tuning);
extern void sift_derived_set_options(Relation index, const List *cmds);
extern void sift_derived_localize_base(Relation index);
extern void sift_derived_partition_ddl(Node *stmt);
extern void sift_derived_sync_index_partitions(Oid oid);
extern void sift_derived_sync_parent_depend(Relation index);
extern List *sift_derived_drop_bases(Relation heap, List *drop, bool concurrent);
extern void sift_derived_restore_bases(Relation heap, Relation base, List *changed);
extern void sift_derived_renamed_base(Relation heap, Oid base);
extern bool sift_derived_capture_identity(Relation heap, Relation index, uint32 *base_schema_hash, uint32 *spec_hash);
extern void sift_derived_rekey(Relation heap, Relation index, uint32 old_base_schema_hash, uint32 old_spec_hash);
extern bool sift_derived_base_has_derived(Relation base);
extern void sift_derived_check_base_alter(Relation heap, Relation base);
extern bool sift_derived_allows_async_refresh(Relation index);
extern bool sift_derived_options_async_refresh(const void *opts);
extern bool sift_derived_wants_restart(Relation index);
extern void sift_derived_request(Relation index);
extern void sift_derived_request_delayed(Relation index);
extern void sift_derived_request_for_base(Relation base);
extern void sift_derived_request_for_base_part(Relation base, SiftBaseChange change, uint64 dirty);
extern void sift_derived_queue_change(Relation base, SiftBaseChange change, SubTransactionId sub, uint64 rows, bool journal);
extern void sift_derived_flush_requests(void);
extern SiftMaintStep sift_derived_step(Oid indexoid);
extern void sift_derived_refresh_now(Relation heap, Relation index);
extern SiftMaintStep sift_derived_reclaim(Relation index, const SiftMaintClaim *claim);
extern SiftMaintStep sift_derived_reclaim_after(Relation index, const SiftMaintClaim *claim, uint64 skip_gen_from);
extern void sift_derived_maintain(Oid indexoid, struct MaintainResult *res);

#endif
