use proc_macro::{TokenStream, TokenTree};

use crate::{Expansion, split_commas};

#[derive(Default)]
pub(crate) struct Options {
    export: bool,
    sql: bool,
    relation: Option<String>,
    pub(crate) entry: Option<String>,
    plain_abi: bool,
    pub(crate) slices: Vec<[String; 2]>,
}

pub(crate) fn parse(input: TokenStream) -> Expansion<Options> {
    let mut options = Options::default();
    for option in split_commas(input) {
        match option.as_slice() {
            [TokenTree::Ident(word)] if word.to_string() == "export" => options.export = true,
            [TokenTree::Ident(word)] if word.to_string() == "sql" => options.sql = true,
            [TokenTree::Ident(word), TokenTree::Punct(_), TokenTree::Ident(name)] if word.to_string() == "relation" => {
                options.relation = Some(name.to_string());
            }
            [TokenTree::Ident(word), TokenTree::Punct(_), TokenTree::Ident(name)] if word.to_string() == "entry" => {
                options.entry = Some(name.to_string());
            }
            [TokenTree::Ident(word), TokenTree::Punct(_), TokenTree::Literal(abi)]
                if word.to_string() == "abi" && abi.to_string() == "\"C\"" =>
            {
                options.plain_abi = true;
            }
            [TokenTree::Ident(word), TokenTree::Group(names)] if word.to_string() == "slice" => {
                let names = split_commas(names.stream());
                let names: Vec<_> = names.into_iter().map(|name| TokenStream::from_iter(name).to_string()).collect();
                let names = names.try_into().map_err(|_| "slice takes the names of a pointer and a count")?;
                options.slices.push(names);
            }
            other => {
                let other: TokenStream = other.iter().cloned().collect();
                return Err(format!("unknown option of a PostgreSQL entry: {other}"));
            }
        }
    }
    let others = options.export
        || options.plain_abi
        || options.relation.is_some()
        || options.entry.is_some()
        || !options.slices.is_empty();
    if options.sql && others {
        return Err(
            "an SQL function takes no other option: it is exported, and its arguments are in SqlCall".to_owned()
        );
    }
    Ok(options)
}

impl Options {
    /// The first argument of `__pg_entry!`.
    pub(crate) fn kind(&self, name: &str) -> String {
        if self.sql {
            return format!("sql pg_finfo_{name} \"sift.export.pg_finfo_{name}\" \"sift.export.{name}\"");
        }
        let relation = self.relation.as_ref().map(|name| format!(", relation = {name}"));
        let kind = if self.export { format!("export \"sift.export.{name}\"") } else { "local".to_owned() };
        let abi = if self.plain_abi { "C" } else { "C-unwind" };
        format!("{kind} {abi:?}{}", relation.unwrap_or_default())
    }
}
