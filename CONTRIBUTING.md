# Contributing

`pg_sift` targets PostgreSQL 17, 18, and 19 with server headers (`pg_config` on `PATH`) and GCC or Clang.

## Build and Test

```sh
make                            # build pg_sift.so (override with PG_CONFIG=/path/to/pg_config)
make installcheck               # regression tests against a running server
make check                      # quick tier in throwaway clusters (~1.5 min on 8 cores)
scripts/ci.sh affected          # only jobs your diff against origin/main can affect (scripts/ci/areas.tsv)
scripts/ci.sh affected --focus  # regression tests covering the changed C functions (scripts/focus/)
```

- `make check` and CI scripts require bash 4+ (on macOS, `brew install bash` and place it first on `PATH`).
- `scripts/pgtest.sh install && scripts/pgtest.sh behavior` runs the fast end-to-end tests of `scripts/ci/behavior.txt` (heap answers against both formats): run it before and after every change. `smoke` and CI run it too.
- Use `scripts/pgtest.sh install && scripts/pgtest.sh start` for an isolated throwaway cluster (`pgtest.sh psql` to connect, `pgtest.sh destroy` to remove).
- Filter jobs with `SIFT_CI_JOBS=REGEX make check` and control parallelism with `SIFT_LANES=N`.
- `scripts/run/coldiff.sh` runs differential tests comparing `sift.enable_agg = on` against `off` across fixtures and randomized shapes (see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)).
- `scripts/run/replication.sh` verifies physical and logical replication (`--container` runs each node in Docker).
- Local builds are incremental with no variable set: `cargo`, `make` and `scripts/pgtest.sh install` keep their state in `rust/target`. A new git worktree starts from the crates its closest sibling compiled, on a filesystem with reflinks: `make` does it before its first build, `scripts/build/seed.sh` before a first `cargo check`. The flags of `.cargo/config.toml` apply from any directory of the checkout; setting `RUSTFLAGS` replaces them and compiles a second copy of every crate.
- `make` and `scripts/pgtest.sh install` run at most ten `cargo build`s at a time on a machine, in the order of arrival across worktrees, and start one only when memory covers its peak and the growth of the others. `scripts/build/rust-queue.sh --status` shows who runs and who waits, `SIFT_RUST_FIRST=FILE` names checkouts that go first and `SIFT_RUST_BUILDS=N` changes the limit (`0` lifts it). `scripts/build/rust-queue.sh run cargo check ...` puts any other build in the same queue; `run cargo test ...` holds its place only while it compiles.
- `SIFT_TESTING=1` (default in `make check` and `pgtest.sh`) builds test-only `sift._test_*` helpers and `pg_sift_test`; normal `make install` never ships them. Switching modes requires `make clean`.
- Add test-only regression files to `TESTING_REGRESS` in the `scripts/build/testing-regress/*.mk` of its area, in byte order so parallel branches merge cleanly (`scripts/check/testing-regress.sh`). Keep limit, privilege, and planner tests free of `sift._test_*` so they also run against the release library (`release-library-regress`).

## Standalone Search Ports

- **SQLite (`sqlite/`):** Test standalone with `sqlite/test.sh` (or `SIFT_SANITIZE=1 sqlite/test.sh` for ASan/UBSan/TSan). `make -C sqlite isa-check` verifies the baseline build uses no POPCNT or SIMD instructions.
- **MariaDB (`mariadb/`):** Built and tested via `scripts/package/mariadb.sh`.
- Both ports compile `src/portable.list` unmodified against their host shims (`src/core/host.h`). Run `sqlite/test.sh` whenever touching portable files.

## Engineering Rules (Enforced by `scripts/lint.sh`)

- **Strict bounded memory:** All allocations obey PostgreSQL's `work_mem` / `maintenance_work_mem` and the unified cache caps (`sift.backend_cache_kb`, `sift.shared_cache_kb`) via `SiftMemTracker`. `scripts/check/memory.sh` and `scripts/check/mem-growth.sh` ban unbounded allocations, `MemoryContextAllocHuge` in operational paths, per-row growth, and allocations in `CurrentMemoryContext` on the path of a `SiftScopeWrite` append callback (a writer allocates in the context it took at init). Every test cluster runs under `scripts/mem/leakcheck.sh`.
- **Errors and invariants:** Every `ERROR` with SQLSTATE `54000`, `0A000`, or `55000` must include `errhint` or `errdetail`; never emit `XX000`. Use `SIFT_INVARIANT(cond, "msg")` for impossible internal states and `ereport` (`XX001`/`XX002`, `40001`) for data/runtime faults (`scripts/check/errors.sh`).
- **Expected test outputs:** Never accept `f`, `NULL`, `FAIL`, or `MISMATCH` in oracle verdict columns of `test/expected/*.out` (`scripts/check/expected-oracle.py`). Pin deterministic codecs (`compression = 'none'` or encoding-only specs) in tests that print byte sizes (`scripts/check/codec-bytes.py`).
- **File size and layout:** Keep C, SQL, shell, and Python files under 1,000 lines (`scripts/check/file-size.sh`). Place sources in their area folder under `src/` (`scripts/build/restructure-src.sh --check`) and classify every file in `src/portable.list`, `src/portable-col.list`, or `src/pg-only.list` (`scripts/check/classified.sh`).
- **Portable core:** Files in `src/portable.list` include only standard C headers, other portable files, and `src/core/host.h` — never PostgreSQL or SQLite headers (`scripts/check/portable.sh`).
- **SQL migration parts:** Add release SQL changes in `sql/<version>/NN-<context>.sql`, never directly to generated `sql/pg_sift--*.sql`. `scripts/build/sql-parts.sh build` assembles them deterministically.
- **Documentation sync:** Options (`docs/options.tsv` → `docs/OPTIONS.md`), SQL reference (`sql/` → `docs/REFERENCE.md`), limits (`src/core/limits.h` → `docs/LIMITS.md`), refusals (`src/agg/planning.h` → `docs/ARCHITECTURE.md`), and messages (`docs/messages.tsv` → `docs/MESSAGES.md`) are generated and drift-checked by `scripts/lint.sh`. Tables in `README.md` are checked by `scripts/check/readme-tables.py` (max 5 columns, max 140 chars/cell).
- **Neutral vocabulary:** `scripts/check/neutral.sh` enforces generic names (`orders`, `events`, `docs`, `customers`, `tenants`, `members`, `items`) and rejects private hosts, IPs, or local paths in files, commits, and PR metadata.

## Rust & FFI Memory-Safety Standards (Enforced by `scripts/lint.sh`)

- **Layout (`rust-format.sh`):** `rustfmt.toml` in the root of the tree sets 120 columns for all Rust code. Run `cargo fmt --all` in `rust/`. `git config blame.ignoreRevsFile .git-blame-ignore-revs` keeps the formatting commit out of `git blame`, and `scripts/land/rebase-fmt.sh` moves an older branch over it.
- **The product shrinks (`rust-loc.py`):** `scripts/check/rust-loc.d` records the code lines of each crate and C directory. New code replaces a path and deletes it in the same commit. Run `scripts/check/rust-loc.py --update` after a deletion. A bug fix or a new feature that needs more lines raises its row with `--raise UNIT "why"`.
- **Pure-Rust isolation:** All 33 non-PG core crates (`sift-codec`, `sift-f2-*`, `sift-bm25`, `sift-planner`, `sift-plan-ir`, `sift-vec`, `sift-cost`, `sift-granule`, `sift-shred`, etc.) stay `#![forbid(unsafe_code)]` with zero `unsafe`. Keep C/PG interop strictly inside `sift-pg-*` and `sift-ffi`.
- **Zero banned UB primitives (`rust-ffi-safety.py` + `rust/clippy.toml`):** Never use `mem::transmute(_copy)`, `mem::zeroed()`, `MaybeUninit::assume_init*()`, `ptr::write_bytes()`, `Vec::set_len()`, `slice::get_unchecked(_mut)()`, Rust-owned `static mut`, `&'static mut` returns, indexed `bag[]` slots, or raw `read_at`/`write_at` offset helpers. Use `sift_pg_base::zero::{FromZeros::new_zeroed, zero_slice, fill_bytes}`, `Default::default()`, `opt_slice_mut(...).fill(...)`, and hoisted slice bounds instead.
- **Guarded FFI slices, strings, copies & alignment:** Use `sift_pg_base::guard::{opt_slice, opt_slice_mut}` (never raw `slice::from_raw_parts(_mut)` outside `sift-pg-base`/`sift-pg-sys`), `opt_cstr` / `cstr_or_empty` / `opt_cstr_bytes` (never unguarded `CStr::from_ptr`), and `copy_opt` or `.copy_from_slice()` (preventing `copy_nonoverlapping(NULL, NULL, 0)` UB). Use `ptr::read_unaligned` / `ptr::write_unaligned` for any `.cast::<T>()` read/write on raw byte or `*c_void` buffers.
- **Typed `#[repr(C)]` layouts & PG FFI newtypes:** Never remove `#[repr(C)]` on surviving FFI structs and never use hardcoded numeric `.byte_add(N)` / `.byte_offset(N)` struct offsets — define `offset_of!`-verified `#[repr(C)]` structs or `sift_pg_sys` `PG_FIELD` accessors. Pass `SysCacheId`, `LockMode`, `BufferLock`, and `BudgetKind` newtypes instead of raw integer literals. Guard nullable C-struct pointer fields with `.as_ref()` / `opt_slice(...).get(...)` before dereferencing or `.add(...)`.
- **Exception, panic & `longjmp` safety:** Wrap throwing C hooks called from Rust in `SIFT_LEAF_TRY` / `SIFT_HOST_TRY` or `MCXT_ALLOC_NO_OOM` (never `PG_RE_THROW()`). Never hold live `Drop` locals (`Vec`, `String`, `Box`, `SiftError`, RAII guards) across diverging PG calls (`pg_result`, `sift_pg_raise_status`, `ereport`); confine allocations to an inner `Result`-returning function/closure. Guard `extern "C"` entrypoints and callbacks against unwinding via `ffi_guard!` / `ffi_catch_or!` or panic-free control flow. Use `pg_backend_local!` (never raw `unsafe impl Sync` cells) so multi-threaded `testing`/TSan builds stay race-free.
- **Idiomatic `std` Rust & build matrix:** Prefer `Result<T, SiftError>` + `?`, `Option<T>`, `impl` methods, `PgMcxtGuard::switch`, `sift_pg_base::pg::ast::{list_iter_*, bms_iter}`, `partition_point`, and struct literals over C-style `SiftStatus`/out-param shims. Keep `#[cfg(...)]` imports on separate `use` lines and verify `-D warnings` across `host-pg`, `host-pg,testing`, `host-pg,sb-shift-3`, `host-embed`, and `sift-simd --features simd-none`. Never use `sprintf`/`strcpy`/`strcat`/`gets` in `postgres/`.

## Catalog Writes and Locking

- Never write catalog rows or assign XIDs inside `VACUUM` (`PROC_IN_VACUUM`) or parallel workers. Route all catalog mutations through `src/core/restrict.c` (`scripts/check/catalog-writes.sh`); let background maintenance workers perform deferred catalog writes.
- Register every heavyweight lock and LWLock acquisition in `scripts/check/locks.tsv` (`scripts/check/locks.sh`). Maintenance operations must never conflict with `RowExclusiveLock` on user tables (`test/t/core/lock_modes.sh`).
- Acquire relation extension locks exclusively through `sift_extension_lock` and `sift_extend_zeroed_to` in `src/core/extlock.c` (`scripts/check/extlock.sh`), which freeze error context names before locking.
- PRs touching parallel workers or snapshot paths must pass on a `--enable-cassert` build (`make pg-assert`).

## Submitting Changes and Releasing

- Add a regression (`test/sql/`) or TAP (`test/t/`) test reproducing the bug before fixing it.
- Keep builds free of compiler warnings and pass `make check` and `scripts/lint.sh`.
- Prefix commit subjects with the subsystem: `col: handle empty granule in range prune`.
- Land PRs via `scripts/land.sh PR` and cut releases via `scripts/release.sh X.Y.Z` after updating `docs/releases/vX.Y.Z.md` and `CHANGELOG.md`.

Contributions are licensed under the [PostgreSQL License](LICENSE).
