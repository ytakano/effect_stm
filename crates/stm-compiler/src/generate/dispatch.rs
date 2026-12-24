//! Dispatch fixed-store calls without exposing their bound arguments or
//! requiring a host scheduler in the generated module.
use super::{Transaction, argument, rust_type};
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use stm_ir::repeat::{Allocation, Step};
use stm_ir::{Argument, Instruction, Type, VerifiedProgram};

fn eligible(program: &VerifiedProgram) -> bool {
    !program.arguments().iter().any(|arg| arg.is_region())
}

// Derive would require B: Copy even though only its store is borrowed.
fn copy_impl(name: Ident, rt: &TokenStream) -> TokenStream {
    quote! {
        impl<B: #rt::Backend, const N: primitive::usize> #rt::__core::marker::Copy
            for #name<'_, B, { N }> {}
        impl<B: #rt::Backend, const N: primitive::usize> #rt::__core::clone::Clone
            for #name<'_, B, { N }>
        {
            fn clone(&self) -> Self { *self }
        }
    }
}

pub(super) fn store(transactions: &[Transaction], rt: &TokenStream) -> TokenStream {
    let mut reads = 0usize;
    let mut writes = 0usize;
    let mut requests = TokenStream::new();
    let mut owned = TokenStream::new();
    let mut replies = TokenStream::new();
    let mut arms = TokenStream::new();
    let mut async_arms = TokenStream::new();
    for (index, Transaction { name, program }) in transactions.iter().enumerate() {
        if !eligible(program) {
            continue;
        }
        reads = reads.max(program.effects().read_bound() as usize);
        writes = writes.max(program.effects().write_bound() as usize);
        let tag = format_ident!("T{index}");
        let result = rust_type(program, program.result_type());
        requests.extend(quote!(#tag(super::#name::Packet<'s, B, { N }>),));
        owned.extend(quote!(#tag(super::#name::OwnedPacket),));
        replies.extend(quote!(#tag(#result),));
        arms.extend(quote! {
            Request::#tag(packet) => match packet.into_call(&self.store, &self.watch) {
                #rt::__core::result::Result::Ok(call) => call.run(cx, policy).map(Reply::#tag),
                #rt::__core::result::Result::Err(error) => #rt::Report {
                    result: #rt::__core::result::Result::Err(error), attempts: 0, conflicts: 0,
                },
            },
        });
        async_arms.extend(quote! {
            Args::#tag(packet) => {
                let call = packet.into_call::<B, { N }, _>(&db.store, &db.watch);
                let result = call.request(cx, policy);
                #rt::retry::Request {
                    report: result.report.map(Reply::#tag),
                    retry: <H as #rt::dispatch::AsyncHook>::access(result.retry),
                }
            }
        });
    }
    if requests.is_empty() {
        return TokenStream::new();
    }
    // Read-only modules need just the single lane required by the scheduler.
    let keys = if writes == 0 { quote!(1) } else { quote!(N) };
    let copy = copy_impl(format_ident!("Request"), rt);
    let table = quote! {
        type Backend = B;
        type Context = super::Context<B, #reads, #writes>;
        type Reply = Reply;
        type Failure = #rt::Error;

        fn key_count(&self) -> primitive::usize { #keys }
        fn context(&self) -> Self::Context { Self::Context::new() }
        fn conflict_slot(cx: &Self::Context) -> #rt::__core::option::Option<primitive::usize> {
            cx.last_conflict_slot()
        }
    };
    // The verifier already bounds accesses by the physical extent of each
    // argument. Keep the full bounds even for budgets above the default.
    quote! {
        use #rt::__core::primitive;
        #[allow(clippy::large_enum_variant, reason = "fixed-size mailboxes cannot box a packet")]
        pub enum Request<'s, B: #rt::Backend, const N: primitive::usize> {
            #requests
        }
        #copy
        #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
        pub enum Reply { #replies }

        #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
        #[allow(clippy::large_enum_variant, reason = "fixed-size mailboxes cannot box arguments")]
        pub(super) enum Args { #owned }
        #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
        pub struct AsyncRequest {
            domain: primitive::u64,
            args: Args,
        }
        impl AsyncRequest {
            pub(super) fn new(domain: primitive::u64, args: Args) -> Self {
                Self { domain, args }
            }
        }
        impl<B: #rt::Backend, const N: primitive::usize, P, D, H> #rt::dispatch::AsyncStore
            for super::Stm<B, { N }, P, D, H>
        where
            H: #rt::__core::marker::Sync + #rt::dispatch::AsyncHook
                + for<'t> #rt::retry::Watch<B::Tx<'t, { N }, #reads, #writes>>,
        {
            type Request = AsyncRequest;
            #table
            fn wake_all(&self) { #rt::Notify::notify(&self.watch) }
            fn request(
                domain: &#rt::dispatch::Domain<Self>, cx: &mut Self::Context,
                request: Self::Request, policy: #rt::Policy,
            ) -> #rt::retry::Request<#rt::dispatch::Report<Self::Reply, Self::Failure>> {
                let db = domain.store();
                if request.domain != domain.id() {
                    return #rt::dispatch::rejected(#rt::Error::ForeignStore);
                }
                if #rt::retry::Admission::closed(&db.watch) {
                    return #rt::dispatch::rejected(#rt::Error::WouldBlock);
                }
                match request.args { #async_arms }
            }
        }
        impl<B: #rt::Backend, const N: primitive::usize, P, D,
             const Q: primitive::usize, T: #rt::spi::WakerPort<{ Q }>>
            #rt::dispatch::AsyncWaitStore<T, { Q }>
            for super::Stm<B, { N }, P, D, #rt::WaitRegistry<T, { Q }>>
        where Self: #rt::dispatch::AsyncStore
        {
            fn registry(&self) -> &#rt::WaitRegistry<T, { Q }> { &self.watch }
        }

        impl<'s, B: #rt::Backend, const N: primitive::usize, P, D, H> #rt::dispatch::Store
            for &'s super::Stm<B, { N }, P, D, H>
        where
            H: #rt::__core::marker::Sync + for<'t> #rt::retry::Watch<B::Tx<'t, { N }, #reads, #writes>>,
        {
            type Request = Request<'s, B, { N }>;
            #table
            fn run(
                &self, cx: &mut Self::Context, request: Self::Request, policy: #rt::Policy,
            ) -> #rt::dispatch::Report<Self::Reply, Self::Failure> {
                match request { #arms }
            }
        }
    }
}

// Visit retained loops once, in reverse source order. Repeated writes through
// one argument can be discarded here, but distinct arguments may alias at
// bind time. Pass all candidates (at most MAX_CELLS) to the runtime.
fn destinations(program: &VerifiedProgram) -> Vec<Ident> {
    fn visit(steps: &[Step], allocation: &Allocation, add: &mut impl FnMut(usize)) {
        for step in steps.iter().rev() {
            match step {
                Step::Write(i, _) => add(*i),
                Step::WriteAt(reg, _) => {
                    if let Type::Slot(i) = allocation.types()[allocation.slot(*reg)] {
                        add(i);
                    }
                }
                Step::Repeat { dst, body } => visit(&body.steps, allocation.nested(*dst), add),
                _ => {}
            }
        }
    }
    let mut vars = Vec::new();
    let mut arrays = Vec::new();
    let mut add = |i: usize| {
        let candidates = match program.arguments()[i] {
            Argument::Var(_) => &mut vars,
            Argument::Array(..) => &mut arrays,
            _ => return,
        };
        if !candidates.contains(&i) {
            candidates.push(i);
        }
    };
    for op in program.instructions().iter().rev() {
        match op {
            Instruction::Write(i, _) => add(*i),
            // A non-u32 Var is resolved at index zero. Typed arrays share
            // the same WriteNode instruction and retain their argument ID.
            Instruction::WriteNode { slot, .. } | Instruction::WriteAt(slot, _) => {
                if let Type::NodeSlot(i, _) | Type::Slot(i) = program.registers()[*slot] {
                    add(i);
                }
            }
            Instruction::Repeat { body, .. } => {
                visit(
                    &program.repeats().bodies[*body].steps,
                    program.allocation(*body),
                    &mut add,
                );
            }
            _ => {}
        }
    }
    // An array base is a coarse fallback only. Evaluating an index here
    // could require shared reads or fail outside the transaction.
    let candidates = if vars.is_empty() { arrays } else { vars };
    candidates.into_iter().map(argument).collect()
}

pub(super) fn call(
    program: &VerifiedProgram,
    index: usize,
    fields: &TokenStream,
    seal: &Ident,
    rt: &TokenStream,
) -> TokenStream {
    if !eligible(program) {
        return TokenStream::new();
    }
    let tag = format_ident!("T{index}");
    let output = rust_type(program, program.result_type());
    let args = (0..program.arguments().len())
        .map(argument)
        .collect::<Vec<_>>();
    let slots = destinations(program);
    let copy = copy_impl(format_ident!("Packet"), rt);
    let decode = quote! {
        fn decode(output: super::#seal::Reply) -> Self::Output {
            match output {
                super::#seal::Reply::#tag(value) => value,
                #[allow(unreachable_patterns)]
                _ => #rt::__core::unreachable!("reply for a different transaction"),
            }
        }
    };
    // Only the scheduler packet is Copy. A direct run still consumes Call.
    quote! {
        #[doc(hidden)]
        pub struct Packet<'s, B: Backend, const N: primitive::usize> {
            db: &'s B::Store<{ N }>,
            #fields
        }
        #copy
        impl<'s, B: Backend, const N: primitive::usize> Packet<'s, B, { N }> {
            pub(super) fn into_call<H>(
                self, store: &B::Store<{ N }>, watch: H,
            ) -> Result<Call<'s, B, { N }, H>, Error> {
                if !ptr::eq(self.db, store) {
                    return Err(Error::ForeignStore);
                }
                Ok(Call { db: self.db, watch, #(#args: self.#args,)* })
            }
        }

        #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
        pub(super) struct OwnedPacket { #fields }
        impl OwnedPacket {
            pub(super) fn into_call<B: Backend, const N: primitive::usize, H>(
                self, db: &B::Store<{ N }>, watch: H,
            ) -> Call<'_, B, { N }, H> {
                Call { db, watch, #(#args: self.#args,)* }
            }
        }
        impl<B: Backend, const N: primitive::usize, C> Call<'_, B, { N }, C> {
            fn prepared<T>(&self, packet: T) -> #rt::dispatch::Prepared<T> {
                #rt::dispatch::Prepared::new(packet, WRITE_BOUND, &[#(self.#slots),*])
            }
        }
        impl<B: Backend, const N: primitive::usize, P, D, H, C>
            #rt::dispatch::AsyncCall<super::Stm<B, { N }, P, D, H>>
            for Call<'_, B, { N }, C>
        where
            super::Stm<B, { N }, P, D, H>: #rt::dispatch::AsyncStore<
                Request = super::#seal::AsyncRequest, Reply = super::#seal::Reply,
            >,
        {
            type Output = #output;
            fn prepare(
                self, domain: &#rt::dispatch::Domain<super::Stm<B, { N }, P, D, H>>,
            ) -> Result<#rt::dispatch::Prepared<super::#seal::AsyncRequest>, Error> {
                if !ptr::eq(self.db, &domain.store().store) {
                    return Err(Error::ForeignStore);
                }
                let packet = OwnedPacket { #(#args: self.#args,)* };
                Ok(self.prepared(super::#seal::AsyncRequest::new(
                    domain.id(), super::#seal::Args::#tag(packet),
                )))
            }
            #decode
        }

        impl<'s, B: Backend, const N: primitive::usize, P, D, H, C>
            #rt::dispatch::BoundCall<&'s super::Stm<B, { N }, P, D, H>>
            for Call<'s, B, { N }, C>
        where
            &'s super::Stm<B, { N }, P, D, H>: #rt::dispatch::Store<
                Request = super::#seal::Request<'s, B, { N }>, Reply = super::#seal::Reply,
            >,
        {
            type Output = #output;
            fn prepare(
                self, store: &&'s super::Stm<B, { N }, P, D, H>,
            ) -> Result<#rt::dispatch::Prepared<super::#seal::Request<'s, B, { N }>>, Error> {
                if !ptr::eq(self.db, &store.store) {
                    return Err(Error::ForeignStore);
                }
                let packet = Packet { db: self.db, #(#args: self.#args,)* };
                Ok(self.prepared(super::#seal::Request::#tag(packet)))
            }
            #decode
        }
    }
}
