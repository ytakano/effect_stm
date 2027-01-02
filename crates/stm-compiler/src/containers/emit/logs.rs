//! The private packet type keeps bound arguments inside the generated module.
//! Both local and delegated workers enter the same verified request loop.
use super::super::Facade;
use super::*;

pub(super) fn emit(m: &Module, rt: &TokenStream, api: Api) -> TokenStream {
    let Api::WorkerWithDefault(facade @ (Facade::Alloc | Facade::Std)) = api else {
        return TokenStream::new();
    };
    let hosted = m.store.shared_layout().unwrap().growable.is_some();
    let std = facade == Facade::Std;
    let mut bindings = TokenStream::new();
    let mut arms = TokenStream::new();
    let mut direct = TokenStream::new();
    let mut waiting_direct = TokenStream::new();
    let mut sync = TokenStream::new();
    let mut asynchronous = TokenStream::new();
    for (index, tx) in m.transactions.iter().enumerate() {
        let name = &tx.name;
        let tag = format_ident!("T{index}");
        let args = (0..tx.args.len()).map(arg).collect::<Vec<_>>();
        let inputs = tx
            .args
            .iter()
            .map(|&t| ty(t, m.store.definitions()))
            .collect::<Vec<_>>();
        let output = ty(tx.output, m.store.definitions());
        let slots = dispatch::destinations(&m.store, &tx.code);
        bindings.extend(quote! {
            impl<S: super::__View, const R: __p::usize, const W: __p::usize>
                #rt::logs::Bound<super::__Database<S>, R, W> for super::#name::Call<'_, S>
            where super::__Database<S>: #rt::logs::Program<R, W, Args = LogArgs, Reply = Reply>
            {
                type Output = #output;
                const READ_BOUND: __p::u32 = super::#name::READ_BOUND;
                fn prepare(self, binding: #rt::logs::Binding<'_, super::__Database<S>>)
                    -> __r<#rt::dispatch::Prepared<LogArgs>, #rt::Error>
                {
                    if !#rt::__core::ptr::eq(self.db, binding.store()) {
                        return __r::Err(#rt::Error::ForeignStore);
                    }
                    __r::Ok(#rt::dispatch::Prepared::new(
                        LogArgs(Args::#tag(#(self.#args),*)), super::#name::WRITE_BOUND, &[#(#slots),*],
                    ))
                }
                fn decode(value: Reply) -> Self::Output {
                    match value {
                        Reply::#tag(v) => v,
                        #[allow(unreachable_patterns)]
                        _ => #rt::__core::unreachable!("reply for a different transaction"),
                    }
                }
            }
        });
        arms.extend(quote! {
            Args::#tag(#(#args),*) => {
                let request = super::#name::Call { db: self, #(#args,)* }.request(cx, policy);
                let __c::Report { result, attempts, conflicts, reasons, shortage } = request.report;
                #rt::retry::Request {
                    report: __c::Report {
                        result: result.map(Reply::#tag), attempts, conflicts, reasons, shortage,
                    },
                    retry: #rt::logs::access(&self.1, request.retry),
                }
            }
        });
        let method = |wait: bool, async_mode: bool| {
            let registry = if wait {
                quote!(#rt::__core::option::Option::Some(&worker.db.1))
            } else {
                quote!(#rt::__core::option::Option::None)
            };
            let receiver = if wait {
                quote!(self)
            } else {
                quote!(&mut self)
            };
            let worker = if wait {
                quote!(&mut self.0.0)
            } else {
                quote!(&mut self.0)
            };
            let keyword = async_mode.then(|| quote!(async));
            let run = if async_mode {
                quote!(future.await)
            } else {
                quote!(#rt::logs::block_on(future))
            };
            quote! {
                #[allow(clippy::too_many_arguments, reason = "preserve the DSL arguments")]
                pub #keyword fn #name(#receiver, #(#args: #inputs),*)
                    -> #rt::LogReport<#output, <Self as LogResult<'a>>::Failure>
                {
                    let worker = #worker;
                    let call = super::#name::bind(worker.db, #(#args),*);
                    let future = worker.run(call, super::#name::K, #registry);
                    #run
                }
            }
        };
        let ordinary = method(false, false);
        if name != "wait" && name != "wait_async" {
            waiting_direct.extend(ordinary.clone());
        }
        direct.extend(ordinary);
        if std {
            sync.extend(method(true, false));
            asynchronous.extend(method(true, true));
        }
    }
    let normalize = hosted.then(|| quote! {
        .map(|slot| {
            if slot < super::FIXED_CELLS {
                slot
            } else {
                super::FIXED_CELLS - #rt::segmented::header::WORDS + #rt::segmented::header::FREE
            }
        })
    });
    // Keep every transaction callable. Move an accessor to the reserved
    // namespace only when the DSL already uses its ordinary name.
    let accessor = |name: &str| {
        if m.transactions.iter().any(|tx| tx.name == name) {
            format_ident!("__{name}")
        } else {
            format_ident!("{name}")
        }
    };
    let capacity = accessor("log_capacity");
    let release = accessor("release_log_blocks");
    let allocated = accessor("allocated_bytes");
    let mut variants = TokenStream::new();
    let backend = quote!(B: #rt::client::WorkerBackend + #rt::spi::GrowingBackend);
    let capacities = quote!(const R: __p::usize, const W: __p::usize);
    for wait in [false, true] {
        if wait && !std {
            continue;
        }
        let direct = if wait { &waiting_direct } else { &direct };
        let hook = if wait {
            quote!(#rt::WaitRegistry<#rt::host::HostWait, 0>)
        } else {
            quote!(#rt::NoWait)
        };
        let view = if wait {
            quote!(super::__Waiting<super::__Storage<B>, #rt::host::HostWait, 0>)
        } else {
            quote!(super::__Storage<B>)
        };
        let database = quote!(super::__Database<#view>);
        let manager = if hosted {
            quote! {
                type Manager = #rt::alloc::Manager<B>;
                type GrowthFailure<'a> = <super::__Storage<B> as #rt::segmented::WaitGrowStep<#hook>>::Failure<'a> where Self: 'a;
                fn manager() -> __r<Self::Manager, #rt::client::SetupError> { #rt::client::manager() }
                fn grow<'a>(&'a self, manager: &mut Self::Manager, shortage: #rt::logs::VerifiedShortage) -> #rt::segmented::GrowthStep<Self::GrowthFailure<'a>> {
                    #rt::segmented::WaitGrowStep::wait_grow_once::<{#rt::alloc::MANAGEMENT_READS},{#rt::alloc::MANAGEMENT_WRITES}>(
                        &self.0, &self.1, shortage.get(), manager, true
                    )
                }
            }
        } else {
            quote! {
                type Manager = ();
                type GrowthFailure<'a> = #rt::__core::convert::Infallible where Self: 'a;
                fn manager() -> __r<(), #rt::client::SetupError> { __r::Ok(()) }
                fn grow(&self, _: &mut (), _: #rt::logs::VerifiedShortage) -> #rt::segmented::GrowthStep<Self::GrowthFailure<'_>> {
                    #rt::__core::unreachable!("fixed stores have no segment shortage")
                }
            }
        };
        let tx = quote!(<super::__Storage<B> as __c::Storage>::Tx<'t, R, W>);
        let bounds = quote!(where for<'t> #tx: #rt::AttemptLog + #rt::BranchWrites);
        let wait_impl = if wait {
            let db = &database;
            let methods = |async_mode: bool| {
                let methods = if async_mode { &asynchronous } else { &sync };
                quote! {
                    impl<'a, #backend, #capacities> LogWait<'_, 'a, #db, R, W, #async_mode> #bounds {
                        #methods
                    }
                }
            };
            let sync = methods(false);
            let future = methods(true);
            quote! {
                pub struct LogWait<'w, 'a, D: #rt::logs::Program<R, W>, #capacities, const A: __p::bool>(&'w mut LogWorker<'a, D, R, W>);
                impl<'a, D: #rt::logs::Program<R, W> + 'a, #capacities, const A: __p::bool>
                    LogResult<'a> for LogWait<'_, 'a, D, R, W, A>
                {
                    type Failure = D::GrowthFailure<'a>;
                }
                impl<'a, #backend, #capacities> LogWorker<'a, #db, R, W> #bounds {
                    pub fn wait(&mut self) -> LogWait<'_, 'a, #db, R, W, false> { LogWait(self) }
                    pub fn wait_async(&mut self) -> LogWait<'_, 'a, #db, R, W, true> { LogWait(self) }
                }
                #sync #future
            }
        } else {
            TokenStream::new()
        };
        variants.extend(quote! {
            impl<#backend, #capacities>
                #rt::logs::Program<R, W> for #database #bounds {
                type B = B;
                type Context = super::Context<B, R, W>;
                type Args = LogArgs;
                type Reply = Reply;
                const SEGMENTS: __p::u32 = super::SEGMENTS as __p::u32;
                #manager
                fn scratch(cx: &mut Self::Context) -> &mut B::Scratch<R, W> { cx.scratch() }
                fn capacity(cx: &Self::Context) -> (__p::usize, __p::usize) { B::log_capacity::<R, W>(cx.scratch_ref()) }
                fn conflict_slot(cx: &Self::Context) -> #rt::__core::option::Option<__p::usize> { cx.last_conflict_slot() #normalize }
                fn key_count(&self) -> __p::usize {
                    if super::WRITE_BOUND == 0 { 1 } else { super::FIXED_CELLS }
                }
                fn closed(&self) -> __p::bool { #rt::retry::Admission::closed(&self.1) }
                fn wake_all(&self) { #rt::Notify::notify(&self.1) }
                fn execute(&self, cx: &mut Self::Context, args: LogArgs, policy: #rt::Policy) -> #rt::retry::Request<__c::Report<Reply>> {
                    match args.0 {#arms}
                }
            }
            impl<'a, #backend, #capacities>
                LogWorker<'a, #database, R, W> #bounds {#direct}
            #wait_impl
        });
    }
    quote! {
        #rt::__with_growing_logs! {
            #[derive(#rt::__core::marker::Copy, #rt::__core::clone::Clone)]
            pub struct LogArgs(Args);
            pub struct LogOwner<D: #rt::logs::Program<R, W>, #capacities>(pub(super) #rt::logs::Owner<D, R, W>);
            impl<D: #rt::logs::Program<R, W>, #capacities> LogOwner<D, R, W> {
                pub fn store(&self) -> &D { self.0.store() }
                pub fn into_store(self) -> D { self.0.into_store() }
                pub fn worker(&self) -> __r<LogWorker<'_, D, R, W>, #rt::client::SetupError> { self.0.worker().map(LogWorker) }
            }
            pub struct LogWorker<'a, D: #rt::logs::Program<R, W>, #capacities>(pub(super) #rt::logs::Worker<'a, D, R, W>);
            impl<D: #rt::logs::Program<R, W>, #capacities> LogWorker<'_, D, R, W> {
                pub fn #capacity(&mut self) -> (__p::usize, __p::usize) { self.0.log_capacity() }
                pub fn #release(&mut self) { self.0.release_log_blocks() }
                pub fn #allocated(&mut self) -> __p::usize { self.0.allocated_bytes() }
            }
            pub trait LogResult<'a> { type Failure; }
            impl<'a, D: #rt::logs::Program<R, W> + 'a, #capacities> LogResult<'a> for LogWorker<'a, D, R, W> {
                type Failure = D::GrowthFailure<'a>;
            }
            #bindings
            #variants
        }
    }
}
