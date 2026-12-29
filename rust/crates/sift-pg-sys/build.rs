use std::{env, fs, io, path::PathBuf};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=../../../postgres/pg_sys_layout.inc");
    if env::var_os("CARGO_FEATURE_HOST_PG").is_none() {
        return Ok(());
    }
    let mut layout = String::from("#[derive(Debug)] #[repr(C)] pub struct SiftPgLayout {");
    let mut api = String::new();
    for line in include_str!("../../../postgres/pg_sys_layout.inc").lines() {
        let (kind, args) = line
            .trim_end_matches(')')
            .split_once('(')
            .ok_or(io::ErrorKind::InvalidData)?;
        let args = args.split(", ").collect::<Vec<_>>();
        let (name, ty) = match (kind, args.as_slice()) {
            ("PG_SIZE", [ty]) => {
                api.push_str(&format!(
                    "#[derive(Debug)] #[repr(C)] pub struct {ty} {{ opaque: [u8; 0] }}\n"
                ));
                (format!("size_{ty}"), "usize")
            }
            ("PG_OFFSET", [field, _, _]) => (field.to_string(), "usize"),
            ("PG_FIELD", [field, ty, _, _, result]) => {
                api.push_str(&format!("getter!(pg_{field}, {field}, {ty}, {result});\n"));
                (field.to_string(), "usize")
            }
            ("PG_RW_FIELD", [field, ty, _, _, result]) => {
                api.push_str(&format!("getter!(pg_{field}, {field}, {ty}, {result});\n"));
                api.push_str(&format!(
                    "setter!(pg_set_{field}, {field}, {ty}, {result});\n"
                ));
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
    fs::write(dir.join("layout.rs"), format!("{layout}}}\n{api}"))
}
