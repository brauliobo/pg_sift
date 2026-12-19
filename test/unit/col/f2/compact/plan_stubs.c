/* Explicit unreached in-tree test doubles for col/f2/compact/plan */
#include "postgres.h"
#include "test/common/pgshim.h"

#define UNREACHED(name) void name(void) { pgshim_unreached(#name); }

UNREACHED(sift_blk_read)
UNREACHED(sift_crc32c)
UNREACHED(sift_index_ident)
UNREACHED(sift_ios_begin_range)
UNREACHED(sift_ios_end)
UNREACHED(sift_ios_next)
UNREACHED(sift_key_spec_valid)
UNREACHED(sift_mem_allocset_create)
UNREACHED(sift_page_expect)
UNREACHED(sift_part_blocked_decompress_all)
UNREACHED(sift_part_blocked_dir_open)
UNREACHED(sift_part_decompress_section)
UNREACHED(sift_part_open)
UNREACHED(sift_tbl_f2_schema_identities)
UNREACHED(sift_tier_host_read)
UNREACHED(sift_wide_read_bytes)
