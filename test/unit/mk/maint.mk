# The queue of the background maintenance (core/maint/sched.c, db.c, sched_reap.c) on a fake host: a clock, the workers it starts and the pids it sees are the test's; the hold of drain.c on a fake queue.
MAINT_TESTS = core/maint/sched/workers core/maint/sched/jobs core/maint/sched_fair core/maint/drain core/maint/preempt_pacer core/maint/pacer_isolation core/maint/pace_wal_debit core/maint/l1_safety core/maint/backoff_limit core/maint/compact_queue_telemetry core/maint/wait_reasons core/shm_maint_scale core/pacer_scale

TESTS    += $(MAINT_TESTS)
AUTOSTUB += $(MAINT_TESTS)
$(foreach t,$(MAINT_TESTS),$(eval XFLAGS_$(t) = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function))

TESTS    += core/maint/pacer
AUTOSTUB += core/maint/pacer
LIB_core/maint/pacer = core/maint/pacer.c
