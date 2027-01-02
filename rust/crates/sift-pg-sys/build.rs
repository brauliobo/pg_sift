use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=../../../postgres/pg_sys_layout.inc");
    if env::var_os("CARGO_FEATURE_HOST_PG").is_none() {
        return Ok(());
    }
    let major =
        ["17", "19"].into_iter().find(|v| env::var_os(format!("CARGO_FEATURE_PG{v}")).is_some()).unwrap_or("18");
    let bindings = format!("bindings/pg{major}.rs");
    println!("cargo:rerun-if-changed={bindings}");
    let bindings = fs::read_to_string(bindings)?;
    let bound =
        |ty: &str| ["struct", "union", "type"].iter().any(|kind| bindings.contains(&format!("pub {kind} {ty} ")));
    let mut layout = String::from("#[derive(Debug)] #[repr(C)] pub struct SiftPgLayout {");
    let mut api = String::new();
    let layout_src = fs::read_to_string("../../../postgres/pg_sys_layout.inc")?;
    for line in layout_src.lines() {
        let (kind, args) = line.trim_end_matches(')').split_once('(').ok_or(io::ErrorKind::InvalidData)?;
        let args = args.split(", ").collect::<Vec<_>>();
        let (name, ty) = match (kind, args.as_slice()) {
            ("PG_SIZE", [ty]) => {
                api.push_str(&if bound(ty) {
                    format!("pub use crate::pg::{ty};\n")
                } else {
                    format!("#[derive(Debug)] #[repr(C)] pub struct {ty} {{ opaque: [u8; 0] }}\n")
                });
                (format!("size_{ty}"), "usize")
            }
            ("PG_OFFSET", [field, _, _]) => (field.to_string(), "usize"),
            ("PG_FIELD", [field, ty, _, _, result]) => {
                api.push_str(&format!("getter!(pg_{field}, {field}, {ty}, {result});\n"));
                (field.to_string(), "usize")
            }
            ("PG_RW_FIELD", [field, ty, _, _, result]) => {
                api.push_str(&format!("getter!(pg_{field}, {field}, {ty}, {result});\n"));
                api.push_str(&format!("setter!(pg_set_{field}, {field}, {ty}, {result});\n"));
                (field.to_string(), "usize")
            }
            ("PG_VALUE", [value, "int32"]) => (value.to_string(), "i32"),
            ("PG_VALUE", [value, "uint32"]) => (value.to_string(), "u32"),
            ("PG_VALUE", [value, "size_t"]) => (value.to_string(), "usize"),
            _ => panic!("invalid layout entry {line}"),
        };
        layout.push_str(&format!("pub {}: {ty},\n", name.to_lowercase()));
    }
    let dir = PathBuf::from(env::var_os("OUT_DIR").ok_or(io::ErrorKind::NotFound)?);
    if env::var_os("CARGO_FEATURE_C_MACROS").is_some() {
        compile_c_macros(&dir)?;
    }
    fs::write(dir.join("layout.rs"), format!("{layout}}}\n{api}"))
}

/// tests/macros.c against the server headers of SIFT_PG_INCLUDE (pg_config --includedir-server), linked into the tests.
fn compile_c_macros(dir: &Path) -> io::Result<()> {
    println!("cargo:rerun-if-env-changed=SIFT_PG_INCLUDE");
    println!("cargo:rerun-if-changed=tests/macros.c");
    println!("cargo:rerun-if-changed=bindings/headers.h");
    println!("cargo:rerun-if-changed=bindings/datum.inc");
    let include = env::var("SIFT_PG_INCLUDE").map_err(io::Error::other)?;
    let object = dir.join("macros.o");
    let compiler = env::var("CC").unwrap_or_else(|_| "cc".into());
    let status = Command::new(compiler)
        .args(["-c", "-O2", "-fPIC", "-w", "-D_GNU_SOURCE", "-isystem", &include, "tests/macros.c", "-o"])
        .arg(&object)
        .status()?;
    println!("cargo:rustc-link-arg-tests={}", object.display());
    status.success().then_some(()).ok_or_else(|| io::Error::other("tests/macros.c does not compile"))
}
