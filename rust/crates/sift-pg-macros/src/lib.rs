#![forbid(unsafe_code)]

mod function;
mod options;

use proc_macro::{Delimiter, Group, TokenStream, TokenTree};

/// Defines a function that PostgreSQL calls, written in safe Rust.
///
/// Parameters implement `FromPg`, and the result is `Result<T, E>` with `T: IntoPg` and
/// `PgError: From<E>`. An error or a panic is raised in PostgreSQL after the body has dropped its
/// values.
///
/// - `#[pg_entry]`: a callback that is passed to PostgreSQL as a function pointer.
/// - `#[pg_entry(export)]`: also a symbol with the name of the function, as a parallel worker needs.
/// - `#[pg_entry(sql)]`: an SQL function. It takes one `SqlCall`, and the result implements `IntoDatum`.
/// - `entry = NAME`: the function stays as written, for callers in Rust, and `NAME` is the entry for C.
///   Only C may use `NAME`: it raises the error that Rust callers get as a `Result`.
///   With `#[unsafe(no_mangle)]`, C calls the entry by the name of the function.
/// - `relation = index`: the parameter whose relation a damage report names.
/// - `abi = "C"`: the entry is `extern "C"` and not `extern "C-unwind"`, for a callback type that is declared so.
/// - `slice(keys, count)`: two C arguments, a pointer and an `i32` count in this order or the other, are
///   one Rust parameter that implements `FromPgSlice`. The name that is a Rust parameter is the pointer.
///
/// A function that takes raw pointers and uses them is an `unsafe fn`, as everywhere.
///
/// The build exports each symbol that has a `sift.export.` marker and hides all others.
#[proc_macro_attribute]
pub fn pg_entry(options: TokenStream, function: TokenStream) -> TokenStream {
    expand(options, function).unwrap_or_else(|message| tokens(&format!("::core::compile_error!({message:?});")))
}

type Expansion<T> = Result<T, String>;

fn expand(options: TokenStream, function: TokenStream) -> Expansion<TokenStream> {
    let options = options::parse(options)?;
    let function = function::parse(function)?;
    let (raw, args) = function.arguments(&options.slices)?;
    let name = options.entry.as_ref().unwrap_or(&function.name);
    let mut input = group(Delimiter::Bracket, tokens(&options.kind(name)));
    input.extend(if options.entry.is_some() { function.entry_head() } else { function.head() });
    input.extend(tokens(&format!("fn {name}")));
    input.extend(group(Delimiter::Parenthesis, raw));
    input.extend(function::with_static(function.result.clone()));
    input.extend(group(Delimiter::Brace, args));
    input.extend(if options.entry.is_some() {
        tokens(&format!("use self::{} as body;", function.name))
    } else {
        function.renamed("body")
    });
    let mut call = tokens("::sift_pg_base::__pg_entry!");
    call.extend(group(Delimiter::Brace, input));
    if options.entry.is_some() {
        call.extend(function.written());
    }
    Ok(call)
}

fn group(delimiter: Delimiter, content: TokenStream) -> TokenStream {
    TokenTree::from(Group::new(delimiter, content)).into()
}

fn tokens(text: &str) -> TokenStream {
    text.parse().unwrap_or_default()
}

/// Splits at the commas that are outside of brackets of any kind.
fn split_commas(input: TokenStream) -> Vec<Vec<TokenTree>> {
    let mut parts = vec![Vec::new()];
    let (mut depth, mut after_minus) = (0_i32, false);
    for token in input {
        let mark = match &token {
            TokenTree::Punct(punct) => punct.as_char(),
            _ => ' ',
        };
        match mark {
            '<' => depth += 1,
            '>' if !after_minus => depth -= 1,
            _ => {}
        }
        after_minus = mark == '-';
        if mark == ',' && depth == 0 {
            parts.push(Vec::new());
        } else if let Some(part) = parts.last_mut() {
            part.push(token);
        }
    }
    parts.retain(|part| !part.is_empty());
    parts
}
