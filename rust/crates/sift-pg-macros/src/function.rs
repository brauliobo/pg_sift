use proc_macro::{Delimiter, Group, TokenStream, TokenTree};

use crate::{Expansion, split_commas, tokens};

pub(crate) struct Function {
    attributes: TokenStream,
    symbol: TokenStream,
    visibility: TokenStream,
    is_unsafe: bool,
    pub(crate) name: String,
    generics: TokenStream,
    params: TokenStream,
    pub(crate) result: TokenStream,
    block: TokenTree,
}

struct Param {
    name: String,
    of: TokenStream,
}

pub(crate) fn parse(input: TokenStream) -> Expansion<Function> {
    let mut input = input.into_iter().peekable();
    let (mut attributes, mut symbol, mut visibility) = (TokenStream::new(), TokenStream::new(), TokenStream::new());
    let mut is_unsafe = false;
    while let Some(token) = input.next() {
        match token.to_string().as_str() {
            "fn" => break,
            "unsafe" => is_unsafe = true,
            "#" => {
                let attribute: TokenStream = [token].into_iter().chain(input.next()).collect();
                let text = attribute.to_string();
                let names_symbol = text.contains("no_mangle") || text.contains("export_name");
                if names_symbol { &mut symbol } else { &mut attributes }.extend(attribute);
            }
            _ => visibility.extend([token]),
        }
    }
    let name = input.next().ok_or("a PostgreSQL entry is a function")?.to_string();
    let mut generics = TokenStream::new();
    let params = loop {
        match input.next().ok_or("the function has no parameter list")? {
            TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis => {
                break group.stream();
            }
            token => generics.extend([token]),
        }
    };
    let mut result: Vec<_> = input.collect();
    let block = result.pop().ok_or("the function has no body")?;
    Ok(Function {
        attributes,
        symbol,
        visibility,
        is_unsafe,
        name,
        generics,
        params,
        result: result.into_iter().collect(),
        block,
    })
}

impl Function {
    /// The function as written, without the name of its C symbol.
    pub(crate) fn written(&self) -> TokenStream {
        let mut out = self.attributes.clone();
        out.extend(self.visibility.clone());
        out.extend(self.renamed(&self.name));
        out
    }

    /// What stands before the name of the C function, when that is the name of this function.
    pub(crate) fn head(&self) -> TokenStream {
        let mut out = self.attributes.clone();
        out.extend(self.symbol.clone());
        out.extend(self.visibility.clone());
        out
    }

    /// What stands before the name of an entry beside this function. The C symbol keeps the name of the function.
    pub(crate) fn entry_head(&self) -> TokenStream {
        let mut out = if self.symbol.to_string().contains("no_mangle") {
            tokens(&format!("#[unsafe(export_name = \"{}\")]", self.name))
        } else {
            self.symbol.clone()
        };
        out.extend(self.visibility.clone());
        out
    }

    /// The function as written, private and under another name.
    pub(crate) fn renamed(&self, name: &str) -> TokenStream {
        let mut out = tokens(&format!("{}fn {name}", if self.is_unsafe { "unsafe " } else { "" }));
        out.extend(self.generics.clone());
        out.extend(crate::group(Delimiter::Parenthesis, self.params.clone()));
        out.extend(self.result.clone());
        out.extend([self.block.clone()]);
        out
    }

    /// The parameters of the C function, and the arguments that it passes to this one.
    pub(crate) fn arguments(&self, slices: &[[String; 2]]) -> Expansion<(TokenStream, TokenStream)> {
        let params = split_commas(self.params.clone());
        let params = params.into_iter().map(param).collect::<Expansion<Vec<_>>>()?;
        for slice in slices {
            let used = slice.iter().filter(|name| params.iter().any(|param| param.name == **name));
            if used.count() != 1 {
                return Err(format!(
                    "one name of slice({}) must be a parameter, the other is the count",
                    slice.join(", ")
                ));
            }
        }
        let (mut raw, mut args) = (TokenStream::new(), TokenStream::new());
        for Param { name, of } in params {
            let of = with_static(of);
            if let Some(slice) = slices.iter().find(|slice| slice.contains(&name)) {
                for part in slice {
                    raw.extend(tokens(&format!("{part}:")));
                    raw.extend(if *part == name {
                        projection("*mut", &of, "FromPgSlice<'static>", "Item")
                    } else {
                        tokens("i32,")
                    });
                }
                let count = slice.iter().find(|part| **part != name).map_or("", String::as_str);
                args.extend(from_pg("FromPgSlice", &format!("{name}, {count}")));
            } else {
                raw.extend(tokens(&format!("{name}:")));
                raw.extend(projection("", &of, "FromPg<'static>", "Raw"));
                args.extend(from_pg("FromPg", &name));
            }
        }
        Ok((raw, args))
    }
}

/// The argument for the function as written, which borrows the running call.
fn from_pg(name: &str, raw: &str) -> TokenStream {
    let entry = "::sift_pg_base::pg::entry";
    tokens(&format!("{entry}::{name}::from_pg({raw}, &{entry}::CallScope::default())?,"))
}

/// `<of as entry::Trait>::Type,` after `prefix`.
fn projection(prefix: &str, of: &TokenStream, name: &str, output: &str) -> TokenStream {
    let mut out = tokens(prefix);
    out.extend(tokens("<"));
    out.extend(of.clone());
    out.extend(tokens(&format!("as ::sift_pg_base::pg::entry::{name}>::{output},")));
    out
}

fn param(param: Vec<TokenTree>) -> Expansion<Param> {
    let written = || param.iter().cloned().collect::<TokenStream>().to_string();
    let named = param.iter().skip_while(|token| token.to_string() == "mut").cloned().collect::<Vec<_>>();
    match named.as_slice() {
        [TokenTree::Ident(name), TokenTree::Punct(colon), of @ ..] if colon.as_char() == ':' => {
            Ok(Param { name: name.to_string(), of: of.iter().cloned().collect() })
        }
        _ => Err(format!("a parameter of a PostgreSQL entry is a name and a type, not `{}`", written())),
    }
}

/// `'static` for every lifetime. The C type of a parameter does not depend on lifetimes.
pub(crate) fn with_static(input: TokenStream) -> TokenStream {
    let mut out = TokenStream::new();
    let mut input = input.into_iter().peekable();
    while let Some(token) = input.next() {
        match token {
            TokenTree::Punct(quote) if quote.as_char() == '\'' => {
                input.next();
                out.extend(tokens("'static"));
            }
            TokenTree::Punct(borrow) if borrow.as_char() == '&' => {
                let named = matches!(input.peek(), Some(TokenTree::Punct(next)) if next.as_char() == '\'');
                out.extend([TokenTree::from(borrow)]);
                out.extend((!named).then(|| tokens("'static")).unwrap_or_default());
            }
            TokenTree::Group(group) => {
                out.extend([TokenTree::from(Group::new(group.delimiter(), with_static(group.stream())))]);
            }
            other => out.extend([other]),
        }
    }
    out
}
