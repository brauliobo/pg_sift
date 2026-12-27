/*
 * sqlite/host/bm25_host.c - Embedded host (SQLite & MariaDB) BM25 leaf
 * primitives, sharing the canonical host leaf implementation from postgres/.
 */
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-value"
#include "postgres/pg_bm25_rt.c"
#pragma GCC diagnostic pop
