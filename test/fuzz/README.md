# Fuzzing and sanitizers

`scripts/run/fuzz.sh [--scale N] [--seed N] [TARGET...]` builds every fuzzer and
randomized harness with AddressSanitizer and UndefinedBehaviorSanitizer and runs
them. It prints `PASS`/`FAIL` per target and exits 1 on any finding.

## Server under ASan

    SANITIZE=1 scripts/pgtest.sh install    # make clean + build with -fsanitize=address,undefined
    scripts/pgtest.sh stop; scripts/pgtest.sh start
    scripts/run/fuzz.sh                         # all targets
    scripts/pgtest.sh sanitizer-report      # exit 1 if the server logged a finding

The PostgreSQL server binary is not instrumented, so `pgtest.sh start`
preloads `libasan`/`libubsan` (`LD_PRELOAD`). It sets
`ASAN_OPTIONS=detect_leaks=1:exitcode=0:abort_on_error=1`: LeakSanitizer
reports the malloc leaks of every server process as it exits, minus PostgreSQL's
own startup allocations (`scripts/mem/lsan.supp`); palloc memory belongs to memory
contexts and is not a malloc leak. The standalone harnesses (`tools/analyze`,
`tools/query`, `tools/codec`) run with leak detection too; their palloc stubs
free the arena at exit (`test/common/mcxtshim.c`). Reports are written to
`$SIFT_TMP/sanitizer/`. The `canary` target loads a deliberately overflowing
module (`asan_canary.c`) and checks that a report appears, which shows the
pipeline works. Plain `scripts/pgtest.sh install` switches back to the normal
build.

ASan only sees `malloc`, stack and global memory. Overruns inside a `palloc`
chunk stay invisible unless they reach the chunk header, which memory-context
checks then catch in assert-enabled builds. The standalone harnesses below use
`malloc` and get full coverage, so prefer them for pointer-heavy code.

## Targets

| Target | Owner | What runs |
|---|---|---|
| `canary` | tests | ASan pipeline self-test (server must be the ASan flavor) |
| `codec` | codec | `tools/codec` randomized property tests against sorted-array references, at every ISA level |
| `blob` | hardening | `tools/codec/fuzz`: bit-flipped, truncated and spliced term blobs; `sift_blob_check` must never read outside the blob, and every accepted blob must decode to the same strictly increasing tids on all ISAs, through the AND/OR/ANDNOT cursors, seeks and counts. `fuzz -s SEED -i ITER` replays one iteration |
| `kernels` | kernels | `tools/kernels` randomized and exhaustive equivalence of SIMD and scalar kernels (`make SANITIZE=1`) |
| `analyze` | analyze | `tools/analyze/harness fuzz N SEED`: random text through the tokenizer, checking its invariants |
| `query` | query | `tools/query/gen.py --mode fuzz` corpus through the standalone parser harness, then through the server (`tools/query/fuzz.sql`: fixpoint deparse, same matches) |
| `colchunk` | safety | `test/fuzz/c/colchunk.c`: the column codec blobs, string and bit lists, unit chunks, unit records, segment dictionaries and schemas (7 modes in one input), at every SIMD level, levels must agree. Coverage guided, 6 s per `--scale` step |
| `bm25` | safety | `rust/crates/sift-bm25/src/bin/bm25_fuzz.rs`, mode 1: `sift_blob_check` then every cursor; an accepted blob must stay inside itself |
| `bm25-raw` | safety | the same target on the query path: bytes nobody verified (`sift_cur_blob`, `sift_post_open`, tf, positions). Clean since 2.0.2; opt-in |
| `shred` | safety | `rust/crates/sift-shred/src/bin/shred_fuzz.rs`: a path spec and a JSON text through the shredder's event interface, the produced document checked (ranges, states, parents at every level), spec deparse a fixed point |
| `f2granule` | safety | `test/fuzz/c/f2granule.c` and `f2sec.c`: Format 2 granule records (backend and worker decoders over the part dictionaries of the granule fixture of `test/unit/col/granule`), deletion vectors (header and checksum made valid, so the granules are read), column delta records and batches (an accepted batch read back row by row), scope cube and time-stride sections, part images (header, sections, `SEC_PREAGG` v2, `SEC_SKIP_INDEX`), scope objects, day blocks, entity-month sections, and the filters, vectors and addresses of a granule at every SIMD level, the levels agreeing (9 modes in one input). Coverage guided |
| `sql` | tests | `test/fuzz/schema.sql` in the server: hostile SiftQL to `sift.parse_query` (failures other than 42601/54000/2201B; disagreements with the SQL reference parser are reported, not fatal) and hostile text to `sift.tokenize` (invariants) |

`scripts/ci.sh quick` runs one scale-1 pass. Full mode defaults to scale 10.
Codec iterations grow from 100 to 3,000, analyzer iterations from 5,000 to
200,000, and random kernel calls from 50,000 to two million. Quick samples
every seventh BM25 kernel grid entry. Full runs the entire grid. The guided
targets use two seconds in quick mode and 60 seconds in full mode, after
loading the generated corpus and fixed findings. Both modes run the same
targets and exercise every supported SIMD level.

`--scale N` controls size and `--budget SEC` repeats the seeded scale-1
pass with a new seed until the run budget expires. `FZ_JOBS` caps concurrent
targets. SQL and query replay have separate databases, and both run after
the ASan canary. Each SQL input is logged as `sift_fuzz input` before use.

## Coverage-guided targets (test/fuzz)

`colchunk`, `bm25`, `shred` and `f2granule` link the decoders without a backend (`f2granule` links the symbols of the server its decoders do not reach as stubs, as `test/unit` does: `test/common/autostub.sh` makes a function that traps and a zeroed variable of the server's size): `test/common/mcxtshim.c` and `fz_shim.c` stand in for the allocator (every `palloc` is its own
malloc, so ASan sees an overrun of a palloc'd object; `MaxAllocSize` is enforced), for `ereport(ERROR)` (a `longjmp` to `fz_try`; the
answer a decoder may give to corrupt bytes is DATA_CORRUPTED, INDEX_CORRUPTED, FEATURE_NOT_SUPPORTED or a limit, any other SQLSTATE is
reported once as `FINDING-LOW`) and for the stream reader. They build with clang as libFuzzer binaries, with gcc (or `FZ_DRIVER=1`)
against `fz_driver.c`, a coverage-guided mutation driver with the same command line. Always ASan and UBSan with `-fno-sanitize-recover=all`
and without `-fwrapv`: signed overflow is a finding here.

    nice make -j4 -C test/fuzz OUT=/tmp/x all                   # colchunk, bm25, shred, f2granule
    FZ_GEN=/tmp/seeds /tmp/x/colchunk                           # the seed corpus from the writers, then exit
    /tmp/x/colchunk -max_total_time=60 -timeout=10 -rss_limit_mb=4096 -artifact_prefix=/tmp/art- /tmp/corpus
    /tmp/x/colchunk /tmp/art-crash-...                          # replay
    nice make -j4 -C test/fuzz OUT=/tmp/x regress               # replay regress/: the crashes of the fixed findings
    nice /tmp/x/bm25 -fork=3 -ignore_crashes=1 -max_total_time=60 /tmp/corpus   # many findings in one run (libFuzzer)

Environment: `FZ_MODE=n` forces the mode of an input (the first byte otherwise), `FZ_SKIP=a,b` skips checks whose finding is recorded
(none now; the name is the argument of `fz_skip`), `FZ_NOERR=1` makes any raised error fatal (a seed that does not parse is a bug of the seed), `FZ_STRICT=1` makes a
wrong SQLSTATE fatal, `FZ_TRACE=1` prints the digest after each step (to see which operation two SIMD levels disagree on),
`UBSAN_OPTIONS=suppressions=test/fuzz/ubsan.supp` skips the UB findings already recorded. `scripts/run/fuzz.sh` sets the skips and
suppressions of the findings that are not fixed yet; delete an entry when its fix lands.

Adding a fuzzer: give it a standalone harness under `tools/<module>/` whose
Makefile accepts `SANITIZE=1` (or always sanitizes), add a function named after
the module to `scripts/run/fuzz.sh`, and add a row here. libFuzzer entry points
(`LLVMFuzzerTestOneInput`) need clang. gcc is the only compiler on this host, so
the harnesses of tools/ drive their own generators; the targets of test/fuzz use libFuzzer where clang has it and their own driver else.
