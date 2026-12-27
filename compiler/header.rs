//! A deliberately narrow C ABI surface. Reject unknown layouts.
use syn::{FnArg, Item, ReturnType, Type};
fn scalar(t: &Type) -> Result<&'static str, String> {
    let name = if let Type::Path(p) = t {
        p.path.get_ident().map(ToString::to_string)
    } else {
        None
    };
    Ok(match name.as_deref() {
        Some("i8") => "int8_t",
        Some("i16") => "int16_t",
        Some("i32") => "int32_t",
        Some("i64") => "int64_t",
        Some("u8") => "uint8_t",
        Some("u16") => "uint16_t",
        Some("u32") => "uint32_t",
        Some("u64") => "uint64_t",
        Some("f32") => "float",
        Some("f64") => "double",
        _ => return Err("header supports fixed-width scalar types only".into()),
    })
}
pub fn generate(file: &syn::File) -> Result<String, String> {
    let mut out = String::from(
        "#pragma once\n#include <stdint.h>\n#ifdef __cplusplus\nextern \"C\" {\n#endif\n",
    );
    let mut count = 0;
    for item in &file.items {
        if matches!(item,Item::ForeignMod(m) if m.items.iter().all(|i|matches!(i,syn::ForeignItem::Fn(_))))
        {
            continue;
        }
        let Item::Fn(f) = item else {
            return Err("header input must contain only functions, avoiding type shadowing".into());
        };
        if !f.attrs.iter().any(|a| a.path().is_ident("no_mangle")) {
            continue;
        }
        let sig = &f.sig;
        let name = sig.ident.to_string();
        if !name.is_ascii()
            || name.starts_with("r#")
            || !sig.generics.params.is_empty()
            || sig.variadic.is_some()
            || sig.asyncness.is_some()
            || sig
                .abi
                .as_ref()
                .and_then(|abi| abi.name.as_ref())
                .map(|n| n.value())
                .as_deref()
                != Some("C")
            || f.attrs
                .iter()
                .any(|a| !a.path().is_ident("no_mangle") && !a.path().is_ident("doc"))
        {
            return Err(format!("unsupported export {name}"));
        }
        let ret = match &sig.output {
            ReturnType::Default => "void",
            ReturnType::Type(_, t) => scalar(t)?,
        };
        let mut args = Vec::new();
        for arg in &sig.inputs {
            let FnArg::Typed(a) = arg else {
                return Err("unexpected self".into());
            };
            args.push(scalar(&a.ty)?)
        }
        if args.is_empty() {
            args.push("void")
        }
        out.push_str(&format!("{ret} {name}({});\n", args.join(", ")));
        count += 1;
    }
    if count == 0 {
        return Err("no #[no_mangle] extern C functions".into());
    }
    out.push_str("#ifdef __cplusplus\n}\n#endif\n");
    Ok(out)
}
