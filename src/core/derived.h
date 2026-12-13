#ifndef SIFT_CORE_DERIVED_H
#define SIFT_CORE_DERIVED_H

#include "core/maint/sched.h"

struct MaintainResult;
struct SiftCheck;
struct StatusRow;
struct SiftColMetaPageData;
struct SiftPartDesc;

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
extern List *sift_derived_drop_bases(Relation heap, List *drop, bool concurrent);
extern void sift_derived_restore_bases(Relation heap, Relation base, List *changed);
extern void sift_derived_renamed_base(Relation heap, Oid base);
extern bool sift_derived_wants_restart(Relation index);
extern void sift_derived_request(Relation index);
extern void sift_derived_request_for_base(Relation base);
extern void sift_derived_request_for_base_part(Relation base, uint64 part_id, bool compressed, uint64 dirty);
extern void sift_derived_queue_change(Relation base, uint64 part_id, bool compressed, uint64 dirty, bool journal);
extern void sift_derived_flush_requests(void);
extern SiftMaintStep sift_derived_step(Oid indexoid);
extern void sift_derived_maintain(Oid indexoid, struct MaintainResult *res);

#endif
