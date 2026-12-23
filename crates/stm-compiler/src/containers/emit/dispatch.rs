//! Fixed shared declarations have a single layout, so the compiler can
//! select scheduling keys without running any part of a transaction.
use super::{Kind, Method, Module, Step, Store, Transaction, arg, ty, value_location};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

fn destinations(store: &Store, code: &[Step]) -> Vec<usize> {
    // Collect the last three distinct words in reverse order. Since these
    // are physical offsets, alias resolution needs no run-time arguments.
    fn push(slots: &mut Vec<usize>, slot: usize) {
        if slots.len() < 3 && !slots.contains(&slot) {
            slots.push(slot);
        }
    }
    fn visit(store: &Store, code: &[Step], direct: &mut Vec<usize>, bases: &mut Vec<usize>) {
        use Method::*;
        for step in code.iter().rev() {
            match step {
                Step::If { body, .. } | Step::Inline { body, .. } => {
                    visit(store, body, direct, bases);
                }
                Step::OrElse { left, right, .. } => {
                    visit(store, right, direct, bases);
                    visit(store, left, direct, bases);
                }
                Step::Match { arms, .. } => {
                    for arm in arms.iter().rev() {
                        visit(store, arm, direct, bases);
                    }
                }
                Step::Call(op, _) => {
                    let field = store.fields()[op.field];
                    let base = field.base as usize;
                    match op.method {
                        Write | WriteField(_) => {
                            if matches!(field.kind, Kind::Value(_, None)) {
                                push(direct, value_location(store, *op).0);
                            } else {
                                // Array writes use the start of the array, even for
                                // a projection or an index that will fail its check.
                                push(bases, base);
                            }
                        }
                        MoveTo(dst) => {
                            push(bases, store.fields()[dst].base as usize);
                            push(bases, base);
                        }
                        PushFront | PushBack | PopFront | PopBack | Insert | Remove => {
                            push(bases, base);
                        }
                        Read | ReadField(_) | Len | PeekFront | PeekBack | Contains | At | Get
                        | Range | RangeAt => {}
                    }
                }
                _ => {}
            }
            if direct.len() == 3 {
                break;
            }
        }
    }
    let (mut direct, mut bases) = (Vec::new(), Vec::new());
    visit(store, code, &mut direct, &mut bases);
    if direct.is_empty() { bases } else { direct }
}

pub(super) fn store(m: &Module, rt: &TokenStream) -> TokenStream {
    let defs = m.store.definitions();
    let mut requests = TokenStream::new();
    let mut replies = TokenStream::new();
    let mut arms = TokenStream::new();
    for (index, tx) in m.transactions.iter().enumerate() {
        let name = &tx.name;
        let tag = format_ident!("T{index}");
        let args = (0..tx.args.len()).map(arg).collect::<Vec<_>>();
        let inputs = tx.args.iter().map(|&t| ty(t, defs));
        let output = ty(tx.output, defs);
        requests.extend(quote!(#tag(#(#inputs),*),));
        replies.extend(quote!(#tag(#output),));
        arms.extend(quote! {
            Args::#tag(#(#args),*) => super::#name::Call { db: request.db, #(#args,)* }
                .run(cx, policy).into_dispatch().map(Reply::#tag),
        });
    }
    let attempt =
        quote!(<S::Storage as __c::Storage>::Tx<'t, { super::READ_BOUND }, { super::WRITE_BOUND }>);
    let choice = m.transactions.iter().any(|tx| !tx.branch_writes.is_empty());
    let branch = choice.then(|| quote!(for<'t> #attempt: #rt::BranchWrites,));
    quote! {
        mod __dispatch {
            #[allow(unused_imports)]
            use super::{__c, __p, __r};
            #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
            #[allow(clippy::large_enum_variant, reason = "fixed-size mailboxes cannot box arguments")]
            pub(super) enum Args { #requests }
            #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
            #[allow(clippy::large_enum_variant, reason = "fixed-size mailboxes cannot box replies")]
            pub enum Reply { #replies }

            pub struct Request<'a, S: super::__View> {
                pub(super) db: &'a super::__Database<S>,
                pub(super) args: Args,
            }
            // Derive would also impose Copy on the store.
            impl<S: super::__View> #rt::__core::marker::Copy for Request<'_, S> {}
            impl<S: super::__View> #rt::__core::clone::Clone for Request<'_, S> {
                fn clone(&self) -> Self { *self }
            }

            impl<'a, S: super::__View> #rt::dispatch::Store for &'a super::__Database<S>
            where
                super::__Database<S>: #rt::__core::marker::Sync,
                for<'t> S::Hook: #rt::retry::Watch<#attempt>,
                #branch
            {
                type Backend = <S::Storage as __c::Storage>::Backend;
                type Context = super::Context<Self::Backend>;
                type Request = Request<'a, S>;
                type Reply = Reply;
                type Failure = #rt::dispatch::SharedError;

                fn key_count(&self) -> __p::usize {
                    if super::WRITE_BOUND == 0 { 1 } else { super::FIXED_CELLS }
                }
                fn context(&self) -> Self::Context { Self::Context::new() }
                fn conflict_slot(cx: &Self::Context) -> #rt::__core::option::Option<__p::usize> {
                    cx.last_conflict_slot()
                }
                fn run(
                    &self, cx: &mut Self::Context, request: Self::Request, policy: #rt::Policy,
                ) -> #rt::dispatch::Report<Self::Reply, Self::Failure> {
                    if !#rt::__core::ptr::eq(*self, request.db) {
                        return #rt::dispatch::Report {
                            result: __r::Err(#rt::dispatch::SharedError::Stm(#rt::Error::ForeignStore)),
                            attempts: 0, conflicts: 0,
                        };
                    }
                    match request.args { #arms }
                }
            }
        }
    }
}

pub(super) fn call(index: usize, tx: &Transaction, store: &Store, rt: &TokenStream) -> TokenStream {
    let tag = format_ident!("T{index}");
    let output = ty(tx.output, store.definitions());
    let args = (0..tx.args.len()).map(arg);
    let slots = destinations(store, &tx.code);
    quote! {
        impl<'a, S: super::__View> #rt::dispatch::BoundCall<&'a super::__Database<S>>
            for Call<'a, S>
        where
            &'a super::__Database<S>: #rt::dispatch::Store<
                Request = super::__dispatch::Request<'a, S>, Reply = super::__dispatch::Reply,
            >,
        {
            type Output = #output;
            fn prepare(
                self, store: &&'a super::__Database<S>,
            ) -> __r<#rt::dispatch::Prepared<super::__dispatch::Request<'a, S>>, #rt::Error> {
                if !#rt::__core::ptr::eq(self.db, *store) {
                    return __r::Err(#rt::Error::ForeignStore);
                }
                let request = super::__dispatch::Request {
                    db: self.db,
                    args: super::__dispatch::Args::#tag(#(self.#args),*),
                };
                __r::Ok(#rt::dispatch::Prepared::new(request, WRITE_BOUND, &[#(#slots),*]))
            }
            fn decode(output: super::__dispatch::Reply) -> Self::Output {
                match output {
                    super::__dispatch::Reply::#tag(value) => value,
                    #[allow(unreachable_patterns)]
                    _ => #rt::__core::unreachable!("reply for a different transaction"),
                }
            }
        }
    }
}
