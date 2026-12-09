#ifndef SIFT_CORE_DERIVED_H
#define SIFT_CORE_DERIVED_H

#include "core/maint/sched.h"

struct MaintainResult;
struct SiftCheck;
struct StatusRow;

extern bool sift_am_oid_is_derived(Oid am);
extern void sift_derived_check(struct SiftCheck *ck, Oid indexoid);
extern Oid sift_derived_base_oid(Relation heap, Oid indexoid);
extern void sift_derived_status(struct StatusRow *row, Relation heap, Relation base, Relation index);
extern void sift_derived_alter(Relation heap, Relation index, bool rebind);
extern bool sift_derived_drop_bases(Relation heap, List *drop);
extern bool sift_derived_wants_restart(Relation index);
extern void sift_derived_request(Relation index);
extern void sift_derived_request_for_base(Relation base);
extern SiftMaintStep sift_derived_step(Oid indexoid);
extern void sift_derived_maintain(Oid indexoid, struct MaintainResult *res);

#endif
