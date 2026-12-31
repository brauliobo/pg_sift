# sift for MariaDB with CMake: the same library as the Makefile (libsift_udf.so), built against the installed headers.
#   cmake -S mariadb -B /tmp/sift-cmake -DCMAKE_BUILD_TYPE=Release && nice cmake --build /tmp/sift-cmake -j4
# Finds the MariaDB server headers with mariadb_config / mysql_config (or -DMDB_INC=<dir with mysql_version.h>) and needs cargo.
# The plugin is the crate rust/crates/sift-mariadb, linked with bridge.c and the C host of today's text engine.
cmake_minimum_required(VERSION 3.16)
project(sift_mariadb C)
add_compile_options(-Werror)

set(CMAKE_C_STANDARD 11)
set(CMAKE_C_EXTENSIONS ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE Release)
endif()
find_package(Threads REQUIRED)

# --- MariaDB headers
if(NOT MDB_INC)
  foreach(cfg mariadb_config mysql_config)
    find_program(MDB_CONFIG ${cfg})
    if(MDB_CONFIG)
      execute_process(COMMAND ${MDB_CONFIG} --variable=pkgincludedir OUTPUT_VARIABLE incdir OUTPUT_STRIP_TRAILING_WHITESPACE ERROR_QUIET)
      if(EXISTS "${incdir}/server/mysql_version.h")
        set(MDB_INC "${incdir}/server")
        break()
      endif()
    endif()
    unset(MDB_CONFIG CACHE)
  endforeach()
endif()
if(NOT MDB_INC OR NOT EXISTS "${MDB_INC}/mysql_version.h")
  message(FATAL_ERROR "MariaDB server headers not found: install the server development package or pass -DMDB_INC=<dir>")
endif()
file(STRINGS "${MDB_INC}/mysql_version.h" mdb_ver_line REGEX "^#define[ \t]+MYSQL_SERVER_VERSION")
string(REGEX REPLACE ".*\"(.*)\".*" "\\1" MDB_VER "${mdb_ver_line}")
message(STATUS "MariaDB headers: ${MDB_INC} (${MDB_VER})")
file(STRINGS ${CMAKE_CURRENT_SOURCE_DIR}/VERSION SIFT_VERSION LIMIT_COUNT 1)

set(ROOT ${CMAKE_CURRENT_SOURCE_DIR}/..)
set(SIFT_INCDIRS ${ROOT}/include ${ROOT})

# the host: the C library vocabulary of sqlite/host, the mapped store and the glue
set(HOST ${ROOT}/sqlite/host/core.c ${ROOT}/sqlite/host/container.c ${ROOT}/sqlite/host/mb.c ${ROOT}/sqlite/host/spool.c ${ROOT}/sqlite/host/stubs.c
  ${ROOT}/sqlite/host/rs.c ${ROOT}/sqlite/host/bm25.c ${ROOT}/sqlite/host/core_util.c host/store.c host/stubs.c host/rs_store.c)
set_source_files_properties(${ROOT}/sqlite/host/rs.c PROPERTIES COMPILE_DEFINITIONS SIFT_RS_EXTERNAL_STORE)

add_library(sift_engine OBJECT ${HOST} bridge.c)
target_include_directories(sift_engine PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/host ${CMAKE_CURRENT_SOURCE_DIR} ${SIFT_INCDIRS})
target_compile_definitions(sift_engine PRIVATE _GNU_SOURCE SIFT_HOST_MARIADB)
target_compile_options(sift_engine PRIVATE -O2 -ffp-contract=off -fwrapv -fno-strict-aliasing -Wall -Wno-declaration-after-statement
  -Wno-unused-function -Wno-misleading-indentation -fvisibility=hidden)
# the portable baseline: x86-64, or armv8-a on Linux/AArch64 (NEON, no LSE or crypto); -march=x86-64 is an error on other architectures
if(CMAKE_SYSTEM_PROCESSOR MATCHES "^(x86_64|AMD64)$")
  target_compile_options(sift_engine PRIVATE -march=x86-64 -mtune=generic)
elseif(CMAKE_SYSTEM_NAME STREQUAL "Linux" AND CMAKE_SYSTEM_PROCESSOR MATCHES "^(aarch64|ARM64)$")
  target_compile_options(sift_engine PRIVATE -march=armv8-a -mtune=generic)
endif()

# function multi-versioning of the hot loops: OFF compiles the baseline body only
option(SIFT_FMV "Compile the hot loops as multi-versioned functions" ON)
if(NOT SIFT_FMV)
  target_compile_definitions(sift_engine PRIVATE SIFT_FMV_DISABLE=1)
endif()

# The plugin and the Rust part of the engine as one static library.
set(SIFT_CARGO_TARGET ${CMAKE_CURRENT_BINARY_DIR}/cargo)
set(SIFT_RS_LIB ${SIFT_CARGO_TARGET}/release/libsift_udf.a)
file(GLOB_RECURSE SIFT_RS_SRCS
  ${ROOT}/rust/Cargo.toml
  ${ROOT}/rust/Cargo.lock
  ${ROOT}/rust/crates/*/Cargo.toml
  ${ROOT}/rust/crates/*/src/*.rs)
add_custom_command(
  OUTPUT ${SIFT_RS_LIB}
  COMMAND ${CMAKE_COMMAND} -E env CARGO_NET_OFFLINE=true SIFT_MDB_SERVER_VERSION=${MDB_VER} SIFT_MDB_RELEASE=${SIFT_VERSION} CARGO_TARGET_DIR=${SIFT_CARGO_TARGET} "RUSTFLAGS=$ENV{RUSTFLAGS}"
    cargo build --manifest-path ${ROOT}/rust/Cargo.toml -p sift-mariadb --lib --locked
    --profile release --no-default-features --features plugin
  DEPENDS ${SIFT_RS_SRCS}
  COMMENT "Building libsift_udf.a")
add_custom_target(sift_rs_build DEPENDS ${SIFT_RS_LIB})

# what the library exports: the functions of sql/functions.sql with their companions
file(STRINGS sql/functions.sql definitions REGEX "^CREATE OR REPLACE")
foreach(definition ${definitions})
  string(REGEX REPLACE ".* FUNCTION ([a-z_]+) .*" "\\1" name "${definition}")
  list(APPEND EXPORTS ${name} ${name}_init ${name}_deinit)
  if(definition MATCHES "AGGREGATE")
    list(APPEND EXPORTS ${name}_clear ${name}_add)
  endif()
endforeach()
list(JOIN EXPORTS ";\n" names)
file(WRITE ${CMAKE_CURRENT_BINARY_DIR}/exports.map "{ global: ${names}; local: *; };\n")
list(TRANSFORM EXPORTS PREPEND "-Wl,-u," OUTPUT_VARIABLE PULL)

# compiles only when the declarations of the crate are those of these headers
add_library(sift_server_abi OBJECT server_abi.c)
target_include_directories(sift_server_abi PRIVATE ${MDB_INC} ${MDB_INC}/private)
target_compile_options(sift_server_abi PRIVATE -w)

add_library(sift_udf SHARED $<TARGET_OBJECTS:sift_engine>)
add_dependencies(sift_udf sift_rs_build sift_server_abi)
set_target_properties(sift_udf PROPERTIES PREFIX "lib" OUTPUT_NAME sift_udf LINKER_LANGUAGE C)
if(CMAKE_SYSTEM_NAME STREQUAL "Linux")
  set(SIFT_RS_LINK_EXTRA -static-libgcc)
endif()
target_link_libraries(sift_udf PRIVATE ${PULL} ${SIFT_RS_LIB} ${SIFT_RS_LINK_EXTRA} m ${CMAKE_DL_LIBS} Threads::Threads
  -Wl,--version-script,${CMAKE_CURRENT_BINARY_DIR}/exports.map -Wl,-Bsymbolic)

install(TARGETS sift_udf LIBRARY DESTINATION lib/mysql/plugin)
install(FILES sql/functions.sql sql/sift.sql DESTINATION share/sift)
