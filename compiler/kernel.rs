//! Closed, typed pointwise IR. Only two f32 inputs and three binary
//! operators exist. The CPU and Metal paths consume the same checked tree.
use crate::diagnostic;
use proc_macro2::TokenStream;
use quote::quote;
use serde::Serialize;
use serde_json::Value;
use syn::{ext::IdentExt, spanned::Spanned, Expr, FnArg, ItemFn, Pat, ReturnType, Stmt, Type};

#[derive(Serialize)]
enum Lane {
    A,
    B,
    Add(Box<Self>, Box<Self>),
    Sub(Box<Self>, Box<Self>),
    Mul(Box<Self>, Box<Self>),
}

impl Lane {
    fn parse(e: &Expr, args: &[syn::Ident], left: &mut usize) -> Result<Self, Value> {
        let invalid = || {
            diagnostic(
                "R4002",
                "expected a parameter or an expression using +, - or *",
                e.span(),
            )
        };
        if let Expr::Paren(p) = e {
            if p.attrs.is_empty() {
                return Self::parse(&p.expr, args, left);
            }
        }
        *left = left
            .checked_sub(1)
            .ok_or_else(|| diagnostic("R4003", "kernel exceeds 63 expression nodes", e.span()))?;
        match e {
            Expr::Path(p) if p.attrs.is_empty() && p.qself.is_none() => {
                let id = p.path.get_ident().ok_or_else(invalid)?.unraw();
                if id == args[0] {
                    Ok(Self::A)
                } else if id == args[1] {
                    Ok(Self::B)
                } else {
                    Err(invalid())
                }
            }
            Expr::Binary(b) if b.attrs.is_empty() => {
                let l = Box::new(Self::parse(&b.left, args, left)?);
                let r = Box::new(Self::parse(&b.right, args, left)?);
                match b.op {
                    syn::BinOp::Add(_) => Ok(Self::Add(l, r)),
                    syn::BinOp::Sub(_) => Ok(Self::Sub(l, r)),
                    syn::BinOp::Mul(_) => Ok(Self::Mul(l, r)),
                    _ => Err(invalid()),
                }
            }
            _ => Err(invalid()),
        }
    }

    fn device(&self) -> TokenStream {
        match self {
            Self::A => quote!(Expr::A),
            Self::B => quote!(Expr::B),
            Self::Add(l, r) | Self::Sub(l, r) | Self::Mul(l, r) => {
                let op = match self {
                    Self::Add(..) => quote!(Add),
                    Self::Sub(..) => quote!(Sub),
                    _ => quote!(Mul),
                };
                let (l, r) = (l.device(), r.device());
                quote!(Expr::#op(&#l, &#r))
            }
        }
    }
}

fn float(t: &Type) -> bool {
    matches!(t, Type::Path(p) if p.qself.is_none() && p.path.is_ident("f32"))
}

pub fn lower(f: &ItemFn) -> Result<(Value, TokenStream), Value> {
    let s = &f.sig;
    let bad = || {
        diagnostic(
            "R4001",
            "expected @kernel fn name(a: f32, b: f32) -> f32 { expression }",
            s.ident.span(),
        )
    };
    if s.asyncness.is_some()
        || s.unsafety.is_some()
        || s.abi.is_some()
        || s.variadic.is_some()
        || !s.generics.params.is_empty()
        || s.generics.where_clause.is_some()
        || !matches!(&s.output,ReturnType::Type(_,t) if float(t))
        || f.attrs
            .iter()
            .any(|a| !a.path().is_ident("doc") && !a.path().is_ident("budget"))
    {
        return Err(bad());
    }
    let mut args = Vec::new();
    for input in &s.inputs {
        let FnArg::Typed(p) = input else {
            return Err(bad());
        };
        let Pat::Ident(i) = &*p.pat else {
            return Err(bad());
        };
        if !float(&p.ty)
            || !p.attrs.is_empty()
            || !i.attrs.is_empty()
            || i.by_ref.is_some()
            || i.mutability.is_some()
            || i.subpat.is_some()
        {
            return Err(bad());
        }
        args.push(i.ident.unraw());
    }
    if args.len() != 2 || args[0] == args[1] {
        return Err(bad());
    }
    let [Stmt::Expr(expr, None)] = &f.block.stmts[..] else {
        return Err(bad());
    };
    let mut remaining = 63;
    let tree = Lane::parse(expr, &args, &mut remaining)?;
    let info = serde_json::json!({"type":"f32","inputs":args.iter().map(ToString::to_string).collect::<Vec<_>>(),"nodes":63-remaining,"expression":tree});
    let device = tree.device();
    let name = &s.ident;
    let vis = &f.vis;
    Ok((
        info,
        quote! {
            #[allow(dead_code)]
            #vis mod #name {
                use crate::compute::{Target,Error,Expr};
                use ::core::primitive::f32;
                use ::core::result::Result;
                pub const EXPR: Expr<'static> = #device;
                pub fn run(a:&[f32], b:&[f32], out:&mut [f32]) -> Result<Target,Error> {
                    if a.len()!=out.len() || b.len()!=out.len() {return Result::Err(Error::Length)}
                    // The concrete signature also rejects shadowed non-primitive f32 types.
                    let lane:fn(f32,f32)->f32 = super::#name;
                    for ((&x,&y), dst) in a.iter().zip(b).zip(out) {
                        *dst=lane(x,y);
                    }
                    Result::Ok(Target::Cpu)
                }
                pub fn dispatch(target:Target,a:&[f32], b:&[f32], out:&mut [f32]) -> Result<Target,Error> {
                    match target {
                        Target::Cpu | Target::Auto => run(a,b,out),
                        Target::Metal => crate::compute::dispatch(target,EXPR,a,b,out)
                    }
                }
            }
        },
    ))
}
