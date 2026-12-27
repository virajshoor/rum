//! Parse expression-bodied functions at file scope. Keep the two replacement
//! tokens the same width so offsets in the user's expression remain usable.
use syn::{
    parse::{ParseStream, Parser},
    Attribute, Expr, Item, Signature, Token, Visibility,
};

fn edits(input: ParseStream<'_>, saw_short: &mut bool) -> syn::Result<Vec<(usize, &'static str)>> {
    let mut result = Vec::new();
    input.call(Attribute::parse_inner)?;
    while !input.is_empty() {
        let probe = input.fork();
        probe.call(Attribute::parse_outer)?;
        probe.parse::<Visibility>()?;
        if probe.parse::<Signature>().is_ok() && probe.peek(Token![=]) {
            *saw_short = true;
            let eq = probe.parse::<Token![=]>()?;
            probe.parse::<Expr>()?;
            let end = probe.parse::<Token![;]>()?;
            result.push((eq.span.byte_range().start, "{"));
            result.push((end.span.byte_range().start, "}"));
            use syn::parse::discouraged::Speculative;
            input.advance_to(&probe);
        } else {
            input.parse::<Item>()?;
        }
    }
    Ok(result)
}

pub fn expand(src: &mut String) -> syn::Result<bool> {
    let mut saw_short = false;
    let parse = |input: ParseStream<'_>| edits(input, &mut saw_short);
    let changes = match parse.parse_str(src) {
        Ok(changes) => changes,
        Err(e) if saw_short => return Err(e),
        Err(_) => return Ok(false),
    };
    for &(i, replacement) in &changes {
        src.replace_range(i..i + 1, replacement);
    }
    Ok(!changes.is_empty())
}

/// Recover Rum attributes after rustfmt. Only touch parsed attributes on
/// functions (top-level or inside inline modules). A comment in an attribute
/// keeps its canonical form.
pub fn surface(mut text: String) -> syn::Result<String> {
    use syn::spanned::Spanned;
    fn collect_attrs(
        items: &[Item],
        text: &str,
        edits: &mut Vec<(std::ops::Range<usize>, String)>,
    ) {
        for item in items {
            match item {
                Item::Fn(f) => {
                    for attr in &f.attrs {
                        let range = attr.span().byte_range();
                        let raw = &text[range.clone()];
                        if raw.contains("//") || raw.contains("/*") {
                            continue;
                        }
                        if raw == "#[kernel]" {
                            edits.push((range, "@kernel".to_owned()));
                        } else if raw == "#[budget(heap = 0)]" {
                            edits.push((range, "@noalloc".to_owned()));
                        } else if attr.path().is_ident("budget")
                            && raw.starts_with("#[budget(")
                            && raw.ends_with(")]")
                        {
                            let inner = raw[2..raw.len() - 1].replace(" = ", ": ");
                            edits.push((range, format!("@{inner}")));
                        }
                    }
                }
                Item::Mod(m) => {
                    if let Some((_, sub_items)) = &m.content {
                        collect_attrs(sub_items, text, edits);
                    }
                }
                _ => {}
            }
        }
    }
    let file = syn::parse_str::<syn::File>(&text)?;
    let mut edits = Vec::new();
    collect_attrs(&file.items, &text, &mut edits);
    edits.sort_by_key(|(r, _)| r.start);
    for (range, replacement) in edits.into_iter().rev() {
        text.replace_range(range, &replacement);
    }
    Ok(text)
}
