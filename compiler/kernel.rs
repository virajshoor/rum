//! Closed, typed pointwise IR. Only two f32 inputs, finite f32 constants,
//! immutable local intermediates, unary negation, and three binary operators
//! exist. The CPU and Metal paths consume the same checked tree.
use crate::diagnostic;
use proc_macro2::TokenStream;
use quote::quote;
use serde::Serialize;
use serde_json::Value;
use syn::{ext::IdentExt, spanned::Spanned, Expr, FnArg, ItemFn, Lit, Pat, ReturnType, Stmt, Type};

#[derive(Clone, Serialize)]
enum Lane {
    A,
    B,
    Const(f32),
    Neg(Box<Self>),
    Add(Box<Self>, Box<Self>),
    Sub(Box<Self>, Box<Self>),
    Mul(Box<Self>, Box<Self>),
}

impl Lane {
    fn nodes(&self) -> usize {
        match self {
            Self::A | Self::B | Self::Const(_) => 1,
            Self::Neg(x) => 1 + x.nodes(),
            Self::Add(l, r) | Self::Sub(l, r) | Self::Mul(l, r) => 1 + l.nodes() + r.nodes(),
        }
    }

    fn parse(
        e: &Expr,
        args: &[syn::Ident],
        locals: &[(syn::Ident, Lane)],
        left: &mut usize,
    ) -> Result<Self, Value> {
        let invalid = || {
            diagnostic(
                "R4002",
                "expected a parameter, local binding, finite f32 literal, or an expression using +, - or *",
                e.span(),
            )
        };
        let too_big = || diagnostic("R4003", "kernel exceeds 63 expression nodes", e.span());
        if let Expr::Paren(p) = e {
            if p.attrs.is_empty() {
                return Self::parse(&p.expr, args, locals, left);
            }
        }
        if let Expr::Path(p) = e {
            if p.attrs.is_empty() && p.qself.is_none() {
                let id = p.path.get_ident().ok_or_else(invalid)?.unraw();
                if let Some((_, bound)) = locals.iter().find(|(k, _)| k == &id) {
                    *left = left.checked_sub(bound.nodes()).ok_or_else(too_big)?;
                    return Ok(bound.clone());
                }
                *left = left.checked_sub(1).ok_or_else(too_big)?;
                if id == args[0] {
                    return Ok(Self::A);
                } else if id == args[1] {
                    return Ok(Self::B);
                } else {
                    return Err(invalid());
                }
            }
            return Err(invalid());
        }
        *left = left.checked_sub(1).ok_or_else(too_big)?;
        match e {
            Expr::Lit(l) if l.attrs.is_empty() => match &l.lit {
                Lit::Float(f) if matches!(f.suffix(), "" | "f32") => {
                    let v = f.base10_parse::<f32>().map_err(|_| invalid())?;
                    if !v.is_finite() {
                        return Err(invalid());
                    }
                    Ok(Self::Const(v))
                }
                Lit::Int(n) if n.suffix() == "f32" => {
                    let v = n.base10_parse::<f32>().map_err(|_| invalid())?;
                    if !v.is_finite() {
                        return Err(invalid());
                    }
                    Ok(Self::Const(v))
                }
                _ => Err(invalid()),
            },
            Expr::Unary(u) if u.attrs.is_empty() && matches!(u.op, syn::UnOp::Neg(_)) => {
                let inner = Box::new(Self::parse(&u.expr, args, locals, left)?);
                Ok(Self::Neg(inner))
            }
            Expr::Binary(b) if b.attrs.is_empty() => {
                let l = Box::new(Self::parse(&b.left, args, locals, left)?);
                let r = Box::new(Self::parse(&b.right, args, locals, left)?);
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
            Self::Const(v) => {
                let bits = v.to_bits();
                quote!(Expr::Const(::core::primitive::f32::from_bits(#bits)))
            }
            Self::Neg(x) => {
                let x = x.device();
                quote!(Expr::Neg(&#x))
            }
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

fn local_ident(pat: &Pat) -> Option<syn::Ident> {
    let i = match pat {
        Pat::Ident(i) => i,
        Pat::Type(pt) if pt.attrs.is_empty() && float(&pt.ty) => match &*pt.pat {
            Pat::Ident(i) => i,
            _ => return None,
        },
        _ => return None,
    };
    if !i.attrs.is_empty() || i.by_ref.is_some() || i.mutability.is_some() || i.subpat.is_some() {
        return None;
    }
    Some(i.ident.unraw())
}

pub fn lower(f: &ItemFn) -> Result<(Value, TokenStream), Value> {
    let s = &f.sig;
    let bad = || {
        diagnostic(
            "R4001",
            "expected @kernel fn name(a: f32, b: f32) -> f32 { [let x = expr;]* expression }",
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
    let Some((Stmt::Expr(expr, None), init_stmts)) = f.block.stmts.split_last() else {
        return Err(bad());
    };
    let mut locals: Vec<(syn::Ident, Lane)> = Vec::new();
    for stmt in init_stmts {
        let Stmt::Local(local) = stmt else {
            return Err(diagnostic(
                "R4001",
                "only immutable let bindings may precede the final @kernel expression",
                stmt.span(),
            ));
        };
        if !local.attrs.is_empty() {
            return Err(diagnostic(
                "R4001",
                "attributes are not supported on @kernel let bindings",
                local.span(),
            ));
        }
        let Some(init) = &local.init else {
            return Err(diagnostic(
                "R4001",
                "@kernel let bindings must be initialized",
                local.span(),
            ));
        };
        if init.diverge.is_some() {
            return Err(diagnostic(
                "R4001",
                "let-else is not supported in @kernel",
                local.span(),
            ));
        }
        let Some(name) = local_ident(&local.pat) else {
            return Err(diagnostic(
                "R4001",
                "expected an immutable identifier or `ident: f32` binding in @kernel",
                local.pat.span(),
            ));
        };
        if name == args[0] || name == args[1] || locals.iter().any(|(k, _)| k == &name) {
            return Err(diagnostic(
                "R4001",
                "duplicate or shadowing binding name in @kernel",
                local.pat.span(),
            ));
        }
        let mut init_rem = 63;
        let bound = Lane::parse(&init.expr, &args, &locals, &mut init_rem)?;
        locals.push((name, bound));
    }
    let mut remaining = 63;
    let tree = Lane::parse(expr, &args, &locals, &mut remaining)?;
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
                #[inline]
                pub fn run(a:&[f32], b:&[f32], out:&mut [f32]) -> Result<Target,Error> {
                    let n = out.len();
                    if a.len() != n || b.len() != n {return Result::Err(Error::Length)}
                    // The concrete signature also rejects shadowed non-primitive f32 types.
                    let _:fn(f32,f32)->f32 = super::#name;
                    let a = &a[..n];
                    let b = &b[..n];
                    for i in 0..n {
                        out[i] = super::#name(a[i], b[i]);
                    }
                    Result::Ok(Target::Cpu)
                }
                #[inline]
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
