//! All scheduling keys refer to stable prefix cells. A conflict hint in
//! a movable segment uses the shared free-count lane of the growable pool.
use super::{Kind, Method, Module, Step, Store, arg, ty, value_location};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

pub(super) fn destinations(store: &Store, code: &[Step]) -> Vec<usize> {
    // Collect the last three distinct words in reverse order. Since these
    // are physical offsets, alias resolution needs no run-time arguments.
    fn push(slots: &mut Vec<usize>, slot: usize) {
        if slots.len() < 3 && !slots.contains(&slot) {
            slots.push(slot);
        }
    }
    fn visit(
        store: &Store,
        code: &[Step],
        direct: &mut Vec<usize>,
        bases: &mut Vec<usize>,
        dynamic: &mut Option<usize>,
    ) {
        use Method::*;
        for step in code.iter().rev() {
            match step {
                Step::If { body, .. } | Step::Repeat { body, .. } | Step::Inline { body, .. } => {
                    visit(store, body, direct, bases, dynamic);
                }
                Step::OrElse { left, right, .. } => {
                    visit(store, right, direct, bases, dynamic);
                    visit(store, left, direct, bases, dynamic);
                }
                Step::Match { arms, .. } => {
                    for arm in arms.iter().rev() {
                        visit(store, arm, direct, bases, dynamic);
                    }
                }
                Step::Call(op, _) => {
                    let field = store.fields()[op.field];
                    let base = field.base as usize;
                    let mut container = |index: usize| {
                        let f = store.fields()[index];
                        push(bases, f.base as usize);
                        if f.shared.is_some_and(|s| s.initial.is_some()) {
                            dynamic.get_or_insert(f.base as usize);
                        }
                    };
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
                            container(dst);
                            container(op.field);
                        }
                        Alloc
                        | Free
                        | NodeWrite(_)
                        | PushFront
                        | PushBack
                        | PopFront
                        | PopBack
                        | Insert
                        | Remove
                        | DequeWrite { .. } => {
                            container(op.field);
                        }
                        Null
                        | IsNull
                        | SameRef
                        | NodeRead(_)
                        | Read
                        | ReadField(_)
                        | Len
                        | PeekFront
                        | PeekBack
                        | Contains
                        | At
                        | Get
                        | Range
                        | RangeAt
                        | DequeRead { .. } => {}
                    }
                }
                _ => {}
            }
        }
    }
    let (mut direct, mut bases, mut dynamic) = (Vec::new(), Vec::new(), None);
    visit(store, code, &mut direct, &mut bases, &mut dynamic);
    let mut keys = if direct.is_empty() { bases } else { direct };
    if let Some(base) = dynamic {
        // The scheduler reverses this list. Prefer a stable container
        // position when a failed attempt touched a movable node.
        keys.retain(|&slot| slot != base);
        keys.truncate(2);
        keys.push(base);
    }
    keys
}

pub(super) fn store(m: &Module, rt: &TokenStream, api: super::Api) -> TokenStream {
    let logs = super::logs::emit(m, rt, api);
    let growable = m.store.shared_layout().unwrap().growable.is_some();
    let normalize = growable.then(|| quote! {
        .map(|slot| {
            if slot < super::FIXED_CELLS {
                slot
            } else {
                super::FIXED_CELLS - #rt::segmented::header::WORDS + #rt::segmented::header::FREE
            }
        })
    });
    let (failure, convert, growth) = if growable {
        (
            quote!(#rt::dispatch::GrowableError<Shortage>),
            quote!(convert),
            growth(rt),
        )
    } else {
        (
            quote!(#rt::dispatch::SharedError),
            quote!(__c::Report::into_dispatch),
            TokenStream::new(),
        )
    };
    let defs = m.store.definitions();
    let mut requests = TokenStream::new();
    let mut replies = TokenStream::new();
    let mut arms = TokenStream::new();
    let mut async_arms = TokenStream::new();
    // Keep order-dependent tags out of the public transaction modules.
    let mut calls = TokenStream::new();
    for (index, tx) in m.transactions.iter().enumerate() {
        let name = &tx.name;
        let tag = format_ident!("T{index}");
        let args = (0..tx.args.len()).map(arg).collect::<Vec<_>>();
        let inputs = tx.args.iter().map(|&t| ty(t, defs));
        let output = ty(tx.output, defs);
        requests.extend(quote!(#tag(#(#inputs),*),));
        replies.extend(quote!(#tag(#output),));
        arms.extend(quote! {
            Args::#tag(#(#args),*) => #convert(super::#name::Call { db: request.db, #(#args,)* }
                .run(cx, policy)).map(Reply::#tag),
        });
        async_arms.extend(quote! {
            Args::#tag(#(#args),*) => {
                let result = super::#name::Call { db, #(#args,)* }.request(cx, policy);
                #rt::retry::Request {
                    report: #convert(result.report).map(Reply::#tag),
                    retry: <S::Hook as #rt::dispatch::AsyncHook>::access(result.retry),
                }
            }
        });
        let slots = destinations(&m.store, &tx.code);
        let decode = quote! {
            fn decode(output: Reply) -> Self::Output {
                match output {
                    Reply::#tag(value) => value,
                    #[allow(unreachable_patterns)]
                    _ => #rt::__core::unreachable!("reply for a different transaction"),
                }
            }
        };
        calls.extend(quote! {
            impl<S: super::__View> #rt::dispatch::AsyncCall<super::__Database<S>>
                for super::#name::Call<'_, S>
            where
                super::__Database<S>: #rt::dispatch::AsyncStore<
                    Request = AsyncRequest, Reply = Reply,
                >,
            {
                type Output = #output;
                fn prepare(
                    self, domain: &#rt::dispatch::Domain<super::__Database<S>>,
                ) -> __r<#rt::dispatch::Prepared<AsyncRequest>, #rt::Error> {
                    if !#rt::__core::ptr::eq(self.db, domain.store()) {
                        return __r::Err(#rt::Error::ForeignStore);
                    }
                    let request = AsyncRequest {
                        domain: domain.id(),
                        args: Args::#tag(#(self.#args),*),
                    };
                    __r::Ok(#rt::dispatch::Prepared::new(
                        request, super::#name::WRITE_BOUND, &[#(#slots),*],
                    ))
                }
                #decode
            }

            impl<'a, S: super::__View> #rt::dispatch::BoundCall<&'a super::__Database<S>>
                for super::#name::Call<'a, S>
            where
                &'a super::__Database<S>: #rt::dispatch::Store<
                    Request = Request<'a, S>, Reply = Reply,
                >,
            {
                type Output = #output;
                fn prepare(
                    self, store: &&'a super::__Database<S>,
                ) -> __r<#rt::dispatch::Prepared<Request<'a, S>>, #rt::Error> {
                    if !#rt::__core::ptr::eq(self.db, *store) {
                        return __r::Err(#rt::Error::ForeignStore);
                    }
                    let request = Request {
                        db: self.db,
                        args: Args::#tag(#(self.#args),*),
                    };
                    __r::Ok(#rt::dispatch::Prepared::new(
                        request, super::#name::WRITE_BOUND, &[#(#slots),*],
                    ))
                }
                #decode
            }
        });
    }
    let attempt =
        quote!(<S::Storage as __c::Storage>::Tx<'t, { super::READ_BOUND }, { super::WRITE_BOUND }>);
    let choice = m.transactions.iter().any(|tx| !tx.branch_writes.is_empty());
    let table = quote! {
        type Backend = <S::Storage as __c::Storage>::Backend;
        type Context = super::Context<Self::Backend>;
        type Reply = Reply;
        type Failure = #failure;

        fn key_count(&self) -> __p::usize {
            if super::WRITE_BOUND == 0 { 1 } else { super::FIXED_CELLS }
        }
        fn context(&self) -> Self::Context { Self::Context::new() }
        fn conflict_slot(cx: &Self::Context) -> #rt::__core::option::Option<__p::usize> {
            cx.last_conflict_slot() #normalize
        }
    };
    let branch = choice.then(|| quote!(for<'t> #attempt: #rt::BranchWrites,));
    quote! {
        mod __dispatch {
            #[allow(unused_imports)]
            use super::{__c, __p, __r};
            #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
            #[allow(clippy::large_enum_variant, reason = "fixed-size mailboxes cannot box arguments")]
            enum Args { #requests }
            #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
            #[allow(clippy::large_enum_variant, reason = "fixed-size mailboxes cannot box replies")]
            pub enum Reply { #replies }

            #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
            pub struct AsyncRequest {
                domain: __p::u64,
                args: Args,
            }

            pub struct Request<'a, S: super::__View> {
                db: &'a super::__Database<S>,
                args: Args,
            }
            // Derive would also impose Copy on the store.
            impl<S: super::__View> #rt::__core::marker::Copy for Request<'_, S> {}
            impl<S: super::__View> #rt::__core::clone::Clone for Request<'_, S> {
                fn clone(&self) -> Self { *self }
            }

            #logs
            #growth
            #calls
            impl<S: super::__View> #rt::dispatch::AsyncStore for super::__Database<S>
            where
                super::__Database<S>: #rt::__core::marker::Sync,
                S::Hook: #rt::dispatch::AsyncHook + for<'t> #rt::retry::Watch<#attempt>,
                #branch
            {
                type Request = AsyncRequest;
                #table
                fn wake_all(&self) { #rt::Notify::notify(&self.1) }
                fn request(
                    domain: &#rt::dispatch::Domain<Self>, cx: &mut Self::Context,
                    request: Self::Request, policy: #rt::Policy,
                ) -> #rt::retry::Request<#rt::dispatch::Report<Self::Reply, Self::Failure>> {
                    let db = domain.store();
                    if request.domain != domain.id() {
                        return #rt::dispatch::rejected(#rt::Error::ForeignStore);
                    }
                    if #rt::retry::Admission::closed(&db.1) {
                        return #rt::dispatch::rejected(#rt::Error::WouldBlock);
                    }
                    match request.args { #async_arms }
                }
            }
            impl<S: __c::Storage, const Q: __p::usize, P: #rt::spi::WakerPort<{Q}>>
                #rt::dispatch::AsyncWaitStore<P, {Q}> for super::__Database<super::__Waiting<S,P,{Q}>>
            where Self: #rt::dispatch::AsyncStore
            {
                fn registry(&self) -> &#rt::WaitRegistry<P, {Q}> { &self.1 }
            }

            impl<'a, S: super::__View> #rt::dispatch::Store for &'a super::__Database<S>
            where
                super::__Database<S>: #rt::__core::marker::Sync,
                for<'t> S::Hook: #rt::retry::Watch<#attempt>,
                #branch
            {
                type Request = Request<'a, S>;
                #table
                fn run(
                    &self, cx: &mut Self::Context, request: Self::Request, policy: #rt::Policy,
                ) -> #rt::dispatch::Report<Self::Reply, Self::Failure> {
                    if !#rt::__core::ptr::eq(*self, request.db) {
                        return #rt::dispatch::Report {
                            result: __r::Err(<Self::Failure as #rt::__core::convert::From<#rt::Error>>::from(#rt::Error::ForeignStore)),
                            attempts: 0, conflicts: 0,
                        };
                    }
                    match request.args { #arms }
                }
            }
        }
    }
}

// Keep the shortage constructor private to the generated table. The issuer
// can inspect its contents but cannot substitute arbitrary allocation counts.
fn growth(rt: &TokenStream) -> TokenStream {
    let submit = |waiting: bool| {
        let (params, view, bound, method, notify) = if waiting {
            (
                quote!(const Q:__p::usize,P:#rt::spi::WaitPort<{Q}>),
                quote!(super::__Waiting<S,P,{Q}>),
                quote!(#rt::segmented::WaitGrow<#rt::WaitRegistry<P,{Q}>>),
                quote!(wait_grow),
                quote!(&self.1,),
            )
        } else {
            (
                TokenStream::new(),
                quote!(S),
                quote!(#rt::segmented::Grow),
                quote!(grow),
                TokenStream::new(),
            )
        };
        quote! {
            impl<'a, S: __c::Storage + #bound, #params> #rt::dispatch::GrowthStore
                for &'a super::__Database<#view>
            {
                type Shortage = Shortage;
                type Manager<const R: __p::usize,const W: __p::usize> = S::Manager<R,W>;
                type Output<T,Role> = S::Output<'a,#rt::dispatch::GrowthReport<T,Shortage,Role>>;
                fn submit<T,Role,const R:__p::usize,const W:__p::usize>(
                    self,
                    request: impl #rt::__core::ops::FnMut() -> #rt::dispatch::GrowthReport<T,Shortage,Role>,
                    manager: &mut Self::Manager<R,W>,
                    growth: #rt::segmented::GrowthPolicy,
                ) -> Self::Output<T,Role> {
                    self.0.#method::<_,R,W>(#notify request, manager, growth)
                }
            }
        }
    };
    let plain = submit(false);
    let waiting = submit(true);
    quote! {
        #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone,
            #rt::__core::fmt::Debug,#rt::__core::cmp::PartialEq,#rt::__core::cmp::Eq)]
        pub struct Shortage(#rt::SegmentedError);

        impl #rt::__core::convert::From<Shortage> for #rt::SegmentedError {
            fn from(s: Shortage) -> Self { s.0 }
        }

        fn convert<T>(report: __c::Report<T>)
            -> #rt::dispatch::Report<T, #rt::dispatch::GrowableError<Shortage>>
        {
            use #rt::dispatch::{GrowableError, SharedError};
            let shortage = report.shortage;
            let report = report.into_dispatch();
            #rt::dispatch::Report {
                result: report.result.map_err(|failure| match (failure, shortage) {
                    (SharedError::Container(__c::Failure::PoolExhausted),
                        #rt::__core::option::Option::Some(s @ #rt::SegmentedError::PoolExhausted { .. }))
                        => GrowableError::PoolExhausted(Shortage(s)),
                    _ => GrowableError::Shared(failure),
                }),
                attempts: report.attempts,
                conflicts: report.conflicts,
            }
        }
        #plain
        #waiting
        impl<S: super::__View> #rt::segmented::AsyncGrowthStore for super::__Database<S>
        where
            Self: #rt::dispatch::AsyncStore<Failure = #rt::dispatch::GrowableError<Shortage>>,
            S::Hook: #rt::Notify,
            S::Storage: #rt::segmented::WaitGrowStep<S::Hook>,
        {
            type Shortage = Shortage;
            type Manager<const R: __p::usize, const W: __p::usize> =
                <S::Storage as #rt::segmented::WaitGrow<S::Hook>>::Manager<R, W>;
            type GrowthFailure<'a> =
                <S::Storage as #rt::segmented::WaitGrowStep<S::Hook>>::Failure<'a> where Self: 'a;
            fn grow_once<'a, const R: __p::usize, const W: __p::usize>(
                &'a self, shortage: Self::Shortage, manager: &mut Self::Manager<R,W>,
                allow_addition: __p::bool,
            ) -> #rt::segmented::GrowthStep<Self::GrowthFailure<'a>> {
                #rt::segmented::WaitGrowStep::wait_grow_once::<R,W>(
                    &self.0, &self.1, #rt::__core::convert::Into::into(shortage), manager, allow_addition,
                )
            }
        }
    }
}
