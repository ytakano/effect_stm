//! Lower verified, structured TIR to ordinary Rust statements.
use crate::{Module, Transaction, compile};
use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::{format_ident, quote};
use stm_ir::{Argument, Expression, Instruction, Location, Type, Value, VerifiedProgram};
use syn::{Error, Result};

/// The public macro forwards its hygienic `$crate` token before the DSL.
pub fn expand(input: TokenStream) -> Result<TokenStream> {
    let mut tokens = input.into_iter();
    let runtime = match tokens.next() {
        Some(TokenTree::Ident(id)) if id == "$crate" => id,
        _ => return Err(Error::new(Span::call_site(), "use stm::stm_module!")),
    };
    let module = compile(tokens.collect())?;
    Ok(emit(&module, quote!(#runtime)))
}

/// Reproduce the generated Rust for host-side diagnostics, using the canonical
/// runtime path in place of the hygienic macro token.
pub fn generated_source(module: &Module) -> TokenStream {
    emit(module, quote!(::stm))
}

fn emit(Module { name, transactions }: &Module, runtime: TokenStream) -> TokenStream {
    let transactions = transactions.iter().map(|Transaction { name, program }| {
        let api = transaction(program);
        quote! {
            pub mod #name {
                use #runtime::{Attempt, AttemptState, Backend, Error, Fault, Policy, Report};
                use #runtime::__core::{convert::TryFrom, ops::ControlFlow, primitive, ptr, result::Result::{self, Ok, Err}};
                #api
            }
        }
    });
    // Keep the outer scope free of imports that could collide with a
    // transaction name, including primitive names and runtime aliases.
    let usize = quote!(#runtime::__core::primitive::usize);
    let u32 = quote!(#runtime::__core::primitive::u32);
    let result = quote!(#runtime::__core::result::Result);
    quote! {
        pub mod #name {
            // Keep the backend layout for benchmark address checks.
            #[repr(transparent)]
            pub struct Stm<B: #runtime::Backend, const N: #usize> {
                store: B::Store<{ N }>,
            }

            pub struct TVar<'s, B: #runtime::Backend, const N: #usize> {
                owner: &'s Stm<B, { N }>,
                slot: #usize,
            }

            pub struct TArray<'s, B: #runtime::Backend, const N: #usize, const L: #u32> {
                owner: &'s Stm<B, { N }>,
                slot: #usize,
            }

            pub struct TArena<'s,B:#runtime::Backend,const N:#usize,const L:#u32,const D:#u32> {
                owner: &'s Stm<B,{N}>,
                slot:#usize,
            }

            pub struct Context<B: #runtime::Backend, const R: #usize, const W: #usize> {
                scratch: B::Scratch<{ R }, { W }>,
            }

            impl<B: #runtime::Backend, const N: #usize> Stm<B, { N }> {
                pub fn new(initial: [#u32; N]) -> Self {
                    Self { store: B::init(initial) }
                }

                pub fn tvar(&self, slot: #usize) -> #result<TVar<'_, B, { N }>, #runtime::Error> {
                    if slot >= N {
                        return #result::Err(#runtime::Error::OutOfBounds);
                    }
                    #result::Ok(TVar { owner: self, slot })
                }

                pub fn array<const L: #u32>(&self, base: #usize) -> #result<TArray<'_, B, { N }, { L }>, #runtime::Error> {
                    let len = <#usize as #runtime::__core::convert::TryFrom<#u32>>::try_from(L)
                        .map_err(|_| #runtime::Error::OutOfBounds)?;
                    if len == 0 || base.checked_add(len).ok_or(#runtime::Error::OutOfBounds)? > N {
                        return #result::Err(#runtime::Error::OutOfBounds);
                    }
                    #result::Ok(TArray { owner:self, slot:base })
                }

                pub fn arena<const L:#u32,const D:#u32>(&self,base:#usize)
                    -> #result<TArena<'_,B,{N},{L},{D}>,#runtime::Error>
                {
                    let invalid=#runtime::Error::OutOfBounds;
                    if L==0 || (D!=1 && D!=2) {return #result::Err(invalid);}
                    let len=<#usize as #runtime::__core::convert::TryFrom<#u32>>::try_from(L)
                        .map_err(|_|invalid)?;
                    let stride=<#usize as #runtime::__core::convert::TryFrom<#u32>>::try_from(D)
                        .map_err(|_|invalid)?.checked_add(1).ok_or(invalid)?;
                    let size=len.checked_mul(stride).ok_or(invalid)?.checked_add(1).ok_or(invalid)?;
                    if base.checked_add(size).ok_or(invalid)? > N {return #result::Err(invalid);}
                    #result::Ok(TArena{owner:self,slot:base})
                }

                pub fn into_values(self) -> [#u32; N] {
                    B::into_values(self.store)
                }

                fn begin<'a, const R: #usize, const W: #usize>(
                    &'a self, cx: &'a mut Context<B, { R }, { W }>,
                ) -> #result<B::Tx<'a, { N }, { R }, { W }>, #runtime::Fault> {
                    B::begin(&self.store, &mut cx.scratch)
                }
            }

            impl<B: #runtime::Backend, const R: #usize, const W: #usize> Context<B, { R }, { W }> {
                pub fn new() -> Self {
                    Self { scratch: B::scratch() }
                }

                pub fn take_counters(&mut self) -> #runtime::__core::option::Option<#runtime::Counters> {
                    B::take_counters(&mut self.scratch)
                }
            }

            #(#transactions)*
        }
    }
}

fn argument(i: usize) -> Ident {
    format_ident!("_arg{i}")
}

fn register(i: usize) -> Ident {
    format_ident!("_reg{i}")
}

fn transaction(program: &VerifiedProgram) -> TokenStream {
    let k = program.longest_path() as u32;
    let reads = program.effects().read_bound();
    let writes = program.effects().write_bound();
    let hash = program.program_hash();
    let mut fields = TokenStream::new();
    let mut params = TokenStream::new();
    let mut checks = TokenStream::new();
    let mut bindings = TokenStream::new();
    for (i, kind) in program.arguments().iter().enumerate() {
        let arg = argument(i);
        match kind {
            Argument::Cell | Argument::Array(_) | Argument::Arena(..) => {
                fields.extend(quote!(#arg: primitive::usize,));
                if let Argument::Arena(len, links) = kind {
                    params.extend(quote!(#arg: super::TArena<'s,B,{N},#len,#links>,));
                } else if let Argument::Array(len) = kind {
                    params.extend(quote!(#arg: super::TArray<'s,B,{N},#len>,));
                } else {
                    params.extend(quote!(#arg: super::TVar<'s, B, { N }>,));
                }
                checks.extend(quote! {
                    if !ptr::eq(db, #arg.owner) {
                        return Err(Error::ForeignStore);
                    }
                });
                bindings.extend(quote!(#arg: #arg.slot,));
            }
            Argument::Scalar => {
                fields.extend(quote!(#arg: primitive::u32,));
                params.extend(quote!(#arg: primitive::u32,));
                bindings.extend(quote!(#arg,));
            }
        }
    }
    let body = body(program);
    let bind_lint = (program.arguments().len() >= 7).then(|| {
        quote! {
            #[allow(clippy::too_many_arguments, reason = "bind preserves the typed positional DSL signature")]
        }
    });
    quote! {
        pub const K: primitive::u32 = #k;
        pub const READ_BOUND: primitive::u32 = #reads;
        pub const WRITE_BOUND: primitive::u32 = #writes;
        pub const PROGRAM_HASH: primitive::u64 = #hash;

        pub struct Call<'s, B: Backend, const N: primitive::usize> {
            db: &'s super::Stm<B, { N }>,
            #fields
        }

        #bind_lint
        pub fn bind<'s, B: Backend, const N: primitive::usize>(
            db: &'s super::Stm<B, { N }>, #params
        ) -> Result<Call<'s, B, { N }>, Error> {
            #checks
            Ok(Call { db, #bindings })
        }

        impl<B: Backend, const N: primitive::usize> Call<'_, B, { N }> {
            pub fn run<const R: primitive::usize, const W: primitive::usize>(
                self, cx: &mut super::Context<B, { R }, { W }>, policy: Policy,
            ) -> Report<primitive::u32> {
                if policy.instruction_budget() >= K {
                    self.run_inner::<false, { R }, { W }>(cx, policy)
                } else {
                    self.run_inner::<true, { R }, { W }>(cx, policy)
                }
            }

            fn run_inner<const METERED: primitive::bool, const R: primitive::usize, const W: primitive::usize>(
                self, cx: &mut super::Context<B, { R }, { W }>, policy: Policy,
            ) -> Report<primitive::u32> {
                let mut state = policy.start();
                loop {
                    let outcome = match self.db.begin(cx) {
                        Err(fault) => Err(fault),
                        Ok(mut tx) => match self.body::<{ METERED }>(&mut tx, &mut state) {
                            Ok(value) => Attempt::commit(tx).map(|()| value),
                            Err(fault) => {
                                Attempt::abort(tx);
                                Err(fault)
                            }
                        },
                    };
                    match state.finish(outcome) {
                        ControlFlow::Break(report) => return report,
                        ControlFlow::Continue(next) => state = next,
                    }
                }
            }

            #[inline]
            fn body<const METERED: primitive::bool>(
                &self, _tx: &mut impl Attempt, state: &mut AttemptState,
            ) -> Result<primitive::u32, Fault> {
                #body
            }
        }
    }
}

fn value(v: Value) -> TokenStream {
    match v {
        Value::Constant(n) => quote!(#n),
        Value::Scalar(i) => {
            let arg = argument(i);
            quote!(self.#arg)
        }
        Value::Register(i) => TokenTree::Ident(register(i)).into(),
    }
}

fn checked(a: Value, b: Value, op: TokenStream) -> TokenStream {
    let (a, b) = (value(a), value(b));
    quote!(primitive::u32::#op(#a, #b).ok_or(Fault::Arithmetic)?)
}

fn location(loc: Location) -> TokenStream {
    match loc {
        Location::Cell(i) => {
            let arg = argument(i);
            quote!(self.#arg)
        }
        Location::Slot(r) => TokenTree::Ident(register(r)).into(),
    }
}

fn expression(program: &VerifiedProgram, expr: Expression) -> TokenStream {
    match expr {
        Expression::Copy(v) => value(v),
        Expression::Null(_) => quote!(0u32),
        Expression::Node(i, index) => {
            let Argument::Arena(len, _) = program.arguments()[i] else {
                unreachable!()
            };
            let index = value(index);
            quote!({
                let index=#index;
                if index>=#len {return Err(Fault::OutOfBounds);}
                index.checked_add(1).ok_or(Fault::OutOfBounds)?
            })
        }
        Expression::IsNull(v) => {
            let v = value(v);
            quote!(#v == 0)
        }
        Expression::SameRef(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a == #b)
        }
        Expression::Root(i) => {
            let arg = argument(i);
            quote!(self.#arg)
        }
        Expression::Field(i, r, link) => {
            let Argument::Arena(_, links) = program.arguments()[i] else {
                unreachable!()
            };
            let arg = argument(i);
            let r = value(r);
            let stride = 1 + links as usize;
            let field = link.map_or(1, |j| 2 + j as usize);
            quote!({
                let index=#r.checked_sub(1).ok_or(Fault::OutOfBounds)?;
                let offset=<primitive::usize as TryFrom<primitive::u32>>::try_from(index)
                    .map_err(|_|Fault::OutOfBounds)?
                    .checked_mul(#stride).ok_or(Fault::OutOfBounds)?
                    .checked_add(#field).ok_or(Fault::OutOfBounds)?;
                self.#arg.checked_add(offset).ok_or(Fault::OutOfBounds)?
            })
        }
        Expression::Resolve(i, index) => {
            let Argument::Array(len) = program.arguments()[i] else {
                unreachable!()
            };
            let arg = argument(i);
            let index = value(index);
            quote!({
                let index = #index;
                if index >= #len {return Err(Fault::OutOfBounds);}
                let offset = <primitive::usize as TryFrom<primitive::u32>>::try_from(index)
                    .map_err(|_| Fault::OutOfBounds)?;
                self.#arg.checked_add(offset).ok_or(Fault::OutOfBounds)?
            })
        }
        Expression::ReadAt(r) => {
            let reg = register(r);
            if let Type::RefSlot(i) = program.registers()[r] {
                let Argument::Arena(len, _) = program.arguments()[i] else {
                    unreachable!()
                };
                quote!({
                    let code=Attempt::read(_tx,#reg)?;
                    if code>#len {return Err(Fault::OutOfBounds);}
                    code
                })
            } else {
                quote!(Attempt::read(_tx,#reg)?)
            }
        }
        Expression::SameAt(a, b) => {
            let (a, b) = (location(a), location(b));
            quote!(#a == #b)
        }
        Expression::Read(i) => {
            let arg = argument(i);
            quote!(Attempt::read(_tx, self.#arg)?)
        }
        Expression::SameSlot(a, b) => {
            let (a, b) = (argument(a), argument(b));
            quote!(self.#a == self.#b)
        }
        Expression::CheckedAdd(a, b) => checked(a, b, quote!(checked_add)),
        Expression::CheckedSub(a, b) => checked(a, b, quote!(checked_sub)),
        Expression::CheckedMul(a, b) => checked(a, b, quote!(checked_mul)),
        Expression::CheckedDiv(a, b) => checked(a, b, quote!(checked_div)),
        Expression::CheckedRem(a, b) => checked(a, b, quote!(checked_rem)),
        Expression::CheckedShl(a, b) => checked(a, b, quote!(checked_shl)),
        Expression::CheckedShr(a, b) => checked(a, b, quote!(checked_shr)),
        Expression::BitAnd(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a & #b)
        }
        Expression::BitXor(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a ^ #b)
        }
        Expression::BitOr(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a | #b)
        }
        Expression::Not(v) => {
            let v = value(v);
            quote!(!#v)
        }
        Expression::Less(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a < #b)
        }
        Expression::Equal(a, b) => {
            let (a, b) = (value(a), value(b));
            quote!(#a == #b)
        }
    }
}

// Verification guarantees properly nested forward branches. Build one Rust
// block per branch, including when several branches share a join point.
fn body(program: &VerifiedProgram) -> TokenStream {
    enum Block {
        Branch(TokenStream),
        Helper(Ident),
    }
    let mut blocks = Vec::new();
    let mut labels: Vec<syn::Lifetime> = Vec::new();
    let mut code = TokenStream::new();
    for (pc, &op) in program.instructions().iter().enumerate() {
        while matches!(blocks.last(), Some((end, _, _)) if *end == pc) {
            let (_, condition, mut parent): (_, _, TokenStream) = blocks.pop().unwrap();
            match condition {
                Block::Branch(test) => parent.extend(quote!(if #test { #code })),
                Block::Helper(reg) => {
                    let label = labels.pop().unwrap();
                    parent.extend(quote!(let #reg: primitive::u32 = #label: { #code };));
                }
            }
            code = parent;
        }
        code.extend(quote!(if METERED {
            state.charge()?;
        }));
        match op {
            Instruction::If { condition, end } => {
                blocks.push((
                    end,
                    Block::Branch(value(condition)),
                    std::mem::take(&mut code),
                ));
            }
            Instruction::Let(dst, expr) => {
                let reg = register(dst);
                let ty = match program.registers()[dst] {
                    Type::Slot(_) | Type::RefSlot(_) => quote!(primitive::usize),
                    Type::Bool => quote!(primitive::bool),
                    Type::U32 | Type::Ref(_) => quote!(primitive::u32),
                };
                let expr = expression(program, expr);
                code.extend(quote!(let #reg: #ty = #expr;));
            }
            Instruction::WriteAt(r, v) => {
                let (reg, v) = (register(r), value(v));
                code.extend(quote!(Attempt::write(_tx,#reg,#v)?;));
            }
            Instruction::Write(i, v) => {
                let (arg, v) = (argument(i), value(v));
                code.extend(quote!(Attempt::write(_tx, self.#arg, #v)?;));
            }
            Instruction::Inline { dst, end } => {
                labels.push(syn::Lifetime::new(
                    &format!("'helper{dst}"),
                    Span::call_site(),
                ));
                blocks.push((end, Block::Helper(register(dst)), std::mem::take(&mut code)));
            }
            Instruction::Check(v) => {
                let v = value(v);
                code.extend(quote!(if !#v { return Err(Fault::WouldBlock); }));
            }
            Instruction::Return(v) => {
                let v = value(v);
                if let Some(label) = labels.last() {
                    code.extend(quote!(break #label #v;));
                } else {
                    code.extend(quote!(return Ok(#v);));
                }
            }
            Instruction::Abort(v) => {
                let v = value(v);
                code.extend(quote!(return Err(Fault::Aborted(#v));));
            }
            Instruction::Retry => code.extend(quote!(return Err(Fault::WouldBlock);)),
        }
    }
    code
}
