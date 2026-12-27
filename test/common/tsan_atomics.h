/*
 * tsan_atomics.h - forced into every ThreadSanitizer build (rules.mk OPT_tsan): the plain reads and writes of PostgreSQL's atomics (port/atomics/generic.h) as
 * acquire loads and release stores, so that ThreadSanitizer sees them as the atomics they are and not as races with the read-modify-write operations on the
 * same value. PostgreSQL orders them with pg_read_barrier() and pg_write_barrier(), fences ThreadSanitizer does not model, so their placement is not checked
 * here; and the spinlock of x86-64 (storage/s_lock.h: an xchg in inline assembly and a plain
 * store) as the acquire exchange and release store it is, which ThreadSanitizer sees as the synchronization it is.
 */
#ifndef SIFT_TEST_TSAN_ATOMICS_H
#define SIFT_TEST_TSAN_ATOMICS_H

/* glibc >= 2.40 redirects siglongjmp through __longjmp_chk under _FORTIFY_SOURCE=3, which matches libtsan's sigsetjmp tracking */
#if defined(__linux__) && !defined(_FORTIFY_SOURCE)
#define _FORTIFY_SOURCE 3
#endif

#define PG_HAVE_ATOMIC_READ_U32
#define PG_HAVE_ATOMIC_WRITE_U32
#define PG_HAVE_ATOMIC_UNLOCKED_WRITE_U32
#define PG_HAVE_ATOMIC_READ_U64
#define PG_HAVE_ATOMIC_WRITE_U64

#define pg_atomic_read_u32_impl(ptr)				__atomic_load_n(&(ptr)->value, __ATOMIC_ACQUIRE)
#define pg_atomic_write_u32_impl(ptr, val)			__atomic_store_n(&(ptr)->value, (val), __ATOMIC_RELEASE)
#define pg_atomic_unlocked_write_u32_impl(ptr, val)	__atomic_store_n(&(ptr)->value, (val), __ATOMIC_RELEASE)
#define pg_atomic_read_u64_impl(ptr)				__atomic_load_n(&(ptr)->value, __ATOMIC_ACQUIRE)
#define pg_atomic_write_u64_impl(ptr, val)			__atomic_store_n(&(ptr)->value, (val), __ATOMIC_RELEASE)

#ifdef __x86_64__
#define S_LOCK(lock)	({ while (__atomic_exchange_n((lock), 1, __ATOMIC_ACQUIRE)) ; 0; })
#define S_UNLOCK(lock)	__atomic_store_n((lock), 0, __ATOMIC_RELEASE)
#endif

#endif							/* SIFT_TEST_TSAN_ATOMICS_H */
