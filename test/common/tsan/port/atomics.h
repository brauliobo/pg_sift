/*
 * tsan/port/atomics.h - PostgreSQL's port/atomics.h in a ThreadSanitizer build (rules.mk puts this directory first on the include path of OPT_tsan), then its
 * read-modify-write operations as the compiler's atomic builtins: on x86 PostgreSQL writes them in inline assembly, which ThreadSanitizer cannot see, so a
 * compare-and-swap that publishes a write would not order it. The plain reads and writes are mapped in tsan_atomics.h, the spinlock too.
 */
#include_next <port/atomics.h>

#ifndef SIFT_TEST_TSAN_PORT_ATOMICS_H
#define SIFT_TEST_TSAN_PORT_ATOMICS_H

#define SIFT_TSAN_RMW(op, ptr, v)	__atomic_##op(&(ptr)->value, (v), __ATOMIC_SEQ_CST)
#define SIFT_TSAN_CAS(ptr, expected, newval) \
	__atomic_compare_exchange_n(&(ptr)->value, (expected), (newval), false, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST)

#define pg_atomic_compare_exchange_u32(ptr, expected, newval)	SIFT_TSAN_CAS(ptr, expected, newval)
#define pg_atomic_compare_exchange_u64(ptr, expected, newval)	SIFT_TSAN_CAS(ptr, expected, newval)
#define pg_atomic_fetch_add_u32(ptr, v)		SIFT_TSAN_RMW(fetch_add, ptr, v)
#define pg_atomic_fetch_add_u64(ptr, v)		SIFT_TSAN_RMW(fetch_add, ptr, v)
#define pg_atomic_fetch_sub_u32(ptr, v)		SIFT_TSAN_RMW(fetch_sub, ptr, v)
#define pg_atomic_fetch_sub_u64(ptr, v)		SIFT_TSAN_RMW(fetch_sub, ptr, v)
#define pg_atomic_fetch_and_u32(ptr, v)		SIFT_TSAN_RMW(fetch_and, ptr, v)
#define pg_atomic_fetch_and_u64(ptr, v)		SIFT_TSAN_RMW(fetch_and, ptr, v)
#define pg_atomic_fetch_or_u32(ptr, v)		SIFT_TSAN_RMW(fetch_or, ptr, v)
#define pg_atomic_fetch_or_u64(ptr, v)		SIFT_TSAN_RMW(fetch_or, ptr, v)
#define pg_atomic_add_fetch_u32(ptr, v)		SIFT_TSAN_RMW(add_fetch, ptr, v)
#define pg_atomic_add_fetch_u64(ptr, v)		SIFT_TSAN_RMW(add_fetch, ptr, v)
#define pg_atomic_sub_fetch_u32(ptr, v)		SIFT_TSAN_RMW(sub_fetch, ptr, v)
#define pg_atomic_sub_fetch_u64(ptr, v)		SIFT_TSAN_RMW(sub_fetch, ptr, v)
#define pg_atomic_read_membarrier_u32(ptr)	__atomic_load_n(&(ptr)->value, __ATOMIC_SEQ_CST)
#define pg_atomic_read_membarrier_u64(ptr)	__atomic_load_n(&(ptr)->value, __ATOMIC_SEQ_CST)

#endif							/* SIFT_TEST_TSAN_PORT_ATOMICS_H */
