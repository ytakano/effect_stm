//! The facade selects the available constructors at macro expansion time.
//! Each build method names a concrete store, so unused services have no
//! representation in the store or its workers.
use super::*;

#[derive(Clone, Copy)]
struct Variant {
    grow: bool,
    wait: bool,
    delegate: bool,
}

impl Variant {
    fn database(self) -> TokenStream {
        if self.wait {
            quote!(__Database<__Waiting<__Storage<__B>, __HostWait, 0>>)
        } else {
            quote!(__Db<__Storage<__B>>)
        }
    }

    fn owner(self) -> Ident {
        if self.wait {
            format_ident!("__WaitingRuntime")
        } else {
            format_ident!("__Runtime")
        }
    }
}

pub(super) fn emit(
    m: &Module,
    rt: &TokenStream,
    facade: Facade,
    parameters: &[Vec<Ident>],
    symbols: bool,
    complete: bool,
    grouped: Option<&TokenStream>,
) -> TokenStream {
    let dynamic = m.store.shared_layout().unwrap().growable;
    let std = facade == Facade::Std;
    let grow = dynamic.is_some();
    let generic = symbols.then(|| quote!(<const __N: __p::usize>));
    let table = symbols.then(|| quote!(__table: &__c::Symbols<'_, __N>));
    let pass = symbols.then(|| quote!(__table));
    let shortcuts = dynamic.map(|(_, _, width)| {
        let width = width as usize;
        let new = complete.then(|| {
            quote! {
                /// Use the declared initial values and allow growth up to the layout limit.
                pub fn new #generic (#table) -> __r<__Db<__Storage>, __client::SetupError> {
                    builder().build(#pass)
                }
                /// Use one version per word with the configured SS-STM width.
                pub fn new_ungrouped #generic (#table)
                    -> __r<__Db<__Storage<#rt::__DefaultBackend>>, __client::SetupError>
                {
                    builder().without_version_groups().build(#pass)
                }
            }
        });
        let grouped = grouped.map(|backend| {
            let db = quote!(__Db<__Storage<#backend>>);
            let new = complete.then(|| {
                quote! {
                    /// Construct a growable store with automatically inferred version groups.
                    pub fn new_grouped #generic (#table) -> __r<#db, __client::SetupError> {
                        builder().version_groups().build(#pass)
                    }
                }
            });
            quote! {
                #rt::__with_version_groups! {
                    impl #rt::__VersionGroupLayout for Initial {
                        type Store = #db;
                    }
                    impl Stm<#backend> {
                        #new
                        /// Initialize a growable store with automatically inferred version groups.
                        pub fn with_initial_grouped #generic (initial: Initial, #table)
                            -> __r<#db, __client::SetupError>
                        {
                            builder().version_groups().with_initial(initial, #pass)
                        }
                    }
                }
            }
        });
        quote! {
            #grouped
            type __Storage<__B = __SelectedBackend> = #rt::alloc::__ContainerStore<
                __B, FIXED_CELLS, SEGMENTS, PER_SEGMENT, #width
            >;
            #new
            /// Use explicit initial values and allow growth up to the layout limit.
            pub fn with_initial #generic (initial: Initial, #table)
                -> __r<__Db<__Storage>, __client::SetupError>
            {
                builder().with_initial(initial, #pass)
            }
            /// Initialize a growable store with one version per word.
            pub fn with_initial_ungrouped #generic (initial: Initial, #table)
                -> __r<__Db<__Storage<#rt::__DefaultBackend>>, __client::SetupError>
            {
                builder().without_version_groups().with_initial(initial, #pass)
            }
        }
    });
    let budget = grow.then(|| quote!(budget: #rt::__core::option::Option<__p::u64>,));
    let unset_budget = grow.then(|| quote!(budget: #rt::__core::option::Option::None,));
    let copy_budget = grow.then(|| quote!(budget: self.budget,));
    let memory_budget = grow.then(|| {
        quote! {
            /// Limit the bytes reserved for segmented storage.
            pub fn memory_budget(mut self, bytes: __p::u64) -> Self {
                self.budget = #rt::__core::option::Option::Some(bytes);
                self
            }
        }
    });
    let capacities = std.then(|| quote!(waiters: __p::usize, delegates: __p::usize,));
    let unset_capacities = std.then(|| quote!(waiters: 0, delegates: 0,));
    let marker = quote!(__backend: #rt::__core::marker::PhantomData,);
    let copy_capacities = std.then(|| quote!(waiters: self.waiters, delegates: self.delegates,));
    let select = grouped.map(|backend| {
        quote! {
            #rt::__with_version_groups! {
                impl<const __W: __p::bool, const __D: __p::bool, __B> __Options<__W, __D, __B> {
                    /// Infer shared versions for words always written together.
                    pub fn version_groups(self) -> __Options<__W, __D, #backend> {
                        __Options { #marker #copy_budget #copy_capacities }
                    }
                }
            }
        }
    });
    let ports = std.then(|| quote!(use #rt::host::HostWait as __HostWait;));
    let services = std.then(|| {
        quote! {
            /// Reserve capacity for concurrent condition waits.
            pub fn waiters(self, waiters: __p::usize) -> __Options<true, __D, __B> {
                __Options { #marker #copy_budget waiters, delegates: self.delegates }
            }
            /// Reserve worker slots for contention-driven request delegation.
            pub fn delegation(self, delegates: __p::usize) -> __Options<__W, true, __B> {
                __Options { #marker #copy_budget waiters: self.waiters, delegates }
            }
        }
    });
    let create = if grow {
        quote! {
            let base = Stm::<__B>::hosted(#rt::alloc::Host);
            let bytes = self.budget.or_else(|| base.maximum_bytes())
                .ok_or(__client::SetupError::BudgetOverflow)?;
            base.budget(bytes).with_initial(initial, #pass).map_err(__client::SetupError::Init)
        }
    } else {
        quote!(Stm::<__B>::with_initial(initial, #pass).map_err(__client::SetupError::Initial))
    };
    // All supported SS-STM clients provide both log inspection and
    // alternative-branch rollback. Share one set of worker methods across
    // default, inferred and ordinary wide stores, even when two coincide.
    let bounds = quote! {
        where for<'t> <__Storage<__B> as __c::Storage>::Tx<'t, READ_BOUND, WRITE_BOUND>:
            #rt::AttemptLog + #rt::BranchWrites
    };
    let mut variants = TokenStream::new();
    let mut logs = TokenStream::new();
    let log_budget = grow.then(|| {
        quote! {
            pub fn memory_budget(mut self, bytes: __p::u64) -> Self {
                self.base.budget = #rt::__core::option::Option::Some(bytes);
                self
            }
        }
    });
    let log_select = grouped.map(|backend| quote! {
        #rt::__with_version_groups! {
            impl<const __W: __p::bool, const __D: __p::bool, __B, const R: __p::usize, const W: __p::usize> __LogOptions<__W, __D, __B, R, W> {
                pub fn version_groups(self) -> __LogOptions<__W, __D, <#backend as #rt::logs::Select>::Dynamic, R, W> {
                    __LogOptions { base: self.base.version_groups().__dynamic(), limits: self.limits, mode: self.mode }
                }
            }
        }
    });
    let log_services = std.then(|| {
        quote! {
            pub fn delegation(self, n: __p::usize) -> __LogOptions<__W, true, __B, R, W> {
                __LogOptions { base: self.base.delegation(n), limits: self.limits, mode: self.mode }
            }
            pub fn waiters(self, n: __p::usize) -> __LogOptions<true, __D, __B, R, W> {
                __LogOptions { base: self.base.waiters(n), limits: self.limits, mode: self.mode }
            }
        }
    });
    let max_k = m
        .transactions
        .iter()
        .map(|tx| tx.bounds.ticks)
        .max()
        .unwrap_or(0);
    let fixed_worker = (!grow).then(|| quote! {
        impl<B: #rt::client::WorkerBackend + #rt::spi::GrowingBackend> Stm<B> {
            pub fn worker_with_log_growth<const R: __p::usize, const W: __p::usize>(&self, limits: #rt::LogLimits)
                -> __r<__dispatch::LogWorker<'_, Self, R, W>, __client::SetupError>
                where for<'t> <__Storage<B> as __c::Storage>::Tx<'t, R, W>: #rt::AttemptLog + #rt::BranchWrites
            {
                #rt::logs::Worker::direct(self, limits).map(__dispatch::LogWorker)
            }
        }
    });
    for (wait, delegate) in [(false, false), (true, false), (false, true), (true, true)] {
        if !std && (wait || delegate) {
            continue;
        }
        let variant = Variant {
            grow,
            wait,
            delegate,
        };
        let db = variant.database();
        let attach = |settings: TokenStream| {
            wait.then(|| {
            // Match WaitRegistry::try_with_cells. Segmented stores broadcast.
            let buckets = if grow {
                quote!(0)
            } else {
                quote!(#rt::__core::cmp::min(FIXED_CELLS, #rt::retry::MAX_BUCKETS).next_power_of_two())
            };
            quote! {
                let db = db.try_with_waiters(__HostWait::with_reader_budget(#settings.waiters, #buckets)?)?;
            }
        })
        };
        let (output, finish) = if delegate {
            let owner = variant.owner();
            (
                quote!(#owner<__B>),
                quote!(#owner(__client::delegate::runtime(db, self.delegates, #max_k)?)),
            )
        } else {
            (db.clone(), quote!(db))
        };
        let (required, initial) = if complete {
            (
                None,
                quote!(<Initial as #rt::__core::default::Default>::default()),
            )
        } else {
            (Some(quote!(initial: Initial,)), quote!(initial))
        };
        let delegates = if delegate {
            quote!(#rt::__core::option::Option::Some(self.base.delegates))
        } else {
            quote!(#rt::__core::option::Option::None)
        };
        let log_attach = attach(quote!(self.base));
        let attach = attach(quote!(self));
        logs.extend(quote! {
            impl<__B: __client::WorkerBackend + #rt::spi::GrowingBackend, const R: __p::usize, const W: __p::usize> __LogOptions<#wait, #delegate, __B, R, W>
                where for<'t> <__Storage<__B> as __c::Storage>::Tx<'t, R, W>: #rt::AttemptLog + #rt::BranchWrites
            {
                pub fn build #generic(self, #required #table) -> __r<__dispatch::LogOwner<#db, R, W>, __client::SetupError> {
                    self.with_initial(#initial, #pass)
                }
                pub fn with_initial #generic(self, initial: Initial, #table) -> __r<__dispatch::LogOwner<#db, R, W>, __client::SetupError> {
                    let db = self.base.__create(initial, #pass)?;
                    #log_attach
                    #rt::logs::Owner::new(db, self.limits, self.mode, #delegates, #max_k).map(__dispatch::LogOwner)
                }
            }
        });
        variants.extend(quote! {
            impl<__B: __client::WorkerBackend> __Options<#wait, #delegate, __B> #bounds {
                pub fn build #generic (self, #required #table)
                    -> __r<#output, __client::SetupError>
                {
                    self.with_initial(#initial, #pass)
                }
                pub fn with_initial #generic (self, initial: Initial, #table)
                    -> __r<#output, __client::SetupError>
                {
                    let db = self.__create(initial, #pass)?;
                    #attach
                    __r::Ok(#finish)
                }
            }
        });
        if grow || wait || delegate {
            variants.extend(variant.worker(m, rt, parameters, &bounds));
        }
    }
    quote! {
        use #rt::client as __client;
        #ports
        #shortcuts
        /// Select optional services before constructing the store.
        pub fn builder() -> __Options<false, false> {
            __Options { #marker #unset_budget #unset_capacities }
        }
        #[must_use]
        pub struct __Options<const __W: __p::bool, const __D: __p::bool, __B = __SelectedBackend> {
            __backend: #rt::__core::marker::PhantomData<fn() -> __B>,
            #budget
            #capacities
        }
        #select
        impl<const __W: __p::bool, const __D: __p::bool, __B: __client::WorkerBackend> __Options<__W, __D, __B> {
            /// Use one version per word while preserving budgets and services.
            pub fn without_version_groups(self) -> __Options<__W, __D, #rt::__DefaultBackend> {
                __Options { #marker #copy_budget #copy_capacities }
            }
            #memory_budget
            #services
            fn __create #generic (&self, initial: Initial, #table)
                -> __r<__Db<__Storage<__B>>, __client::SetupError>
            {
                #create
            }
        }
        #variants
        #rt::__with_growing_logs! {
            #fixed_worker
            #[must_use]
            pub struct __LogOptions<const __W: __p::bool, const __D: __p::bool, __B, const R: __p::usize, const W: __p::usize> {
                base: __Options<__W, __D, __B>,
                limits: #rt::LogLimits,
                mode: #rt::LogDelegation,
            }
            impl<const __W: __p::bool, const __D: __p::bool, __B: #rt::logs::Select> __Options<__W, __D, __B> {
                fn __dynamic(self) -> __Options<__W, __D, __B::Dynamic> {
                    __Options { #marker #copy_budget #copy_capacities }
                }
                pub fn log_growth<const R: __p::usize, const W: __p::usize>(self, limits: #rt::LogLimits) -> __LogOptions<__W, __D, __B::Dynamic, R, W> {
                    __LogOptions { base: self.__dynamic(), limits, mode: #rt::LogDelegation::CommonCapacity }
                }
            }
            impl<const __W: __p::bool, const __D: __p::bool, __B: __client::WorkerBackend, const R: __p::usize, const W: __p::usize> __LogOptions<__W, __D, __B, R, W> {
                pub fn without_version_groups(self) -> __LogOptions<__W, __D, #rt::GrowingSsStm, R, W> {
                    __LogOptions { base: self.base.without_version_groups().__dynamic(), limits: self.limits, mode: self.mode }
                }
                pub fn log_delegation(mut self, mode: #rt::LogDelegation) -> Self {
                    self.mode = mode;
                    self
                }
                #log_budget
                #log_services
            }
            #log_select
            #logs
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Immediate,
    Wait,
    Async,
}

impl Variant {
    fn worker(
        self,
        m: &Module,
        rt: &TokenStream,
        parameters: &[Vec<Ident>],
        bounds: &TokenStream,
    ) -> TokenStream {
        let db = self.database();
        let owner = self.owner();
        let worker = match (self.delegate, self.wait) {
            (false, false) => format_ident!("__GrowingWorker"),
            (false, true) => format_ident!("__WaitingWorker"),
            (true, false) => format_ident!("__DelegatingWorker"),
            (true, true) => format_ident!("__WaitingDelegatingWorker"),
        };
        let (runtime, target, field, init) = if self.delegate {
            (
                quote! {
                    /// Owns this store and the workers' delegation slots.
                    pub struct #owner<__B: __client::WorkerBackend = __SelectedBackend>(__client::delegate::Runtime<#db>) #bounds;
                    impl<__B: __client::WorkerBackend> #owner<__B> #bounds {
                        pub fn store(&self) -> &#db { self.0.store() }
                        pub fn into_store(self) -> #db { self.0.into_store() }
                    }
                },
                quote!(#owner<__B>),
                quote!(issuer: __client::delegate::Issuer<'a, #db>),
                quote!(db: self.store(), issuer: self.0.worker()?),
            )
        } else {
            (
                TokenStream::new(),
                db.clone(),
                quote!(cx: Context<__B>),
                quote!(db: self, cx: Context::new()),
            )
        };
        let manager = self
            .grow
            .then(|| quote!(manager: #rt::alloc::Manager<__B>,));
        let manager_init = self.grow.then(|| quote!(manager: __client::manager()?,));
        let construct = quote!(#worker { #manager_init #init });
        let factory = if self.grow || self.delegate {
            quote! {
                pub fn worker(&self) -> __r<#worker<'_, __B>, __client::SetupError> {
                    __r::Ok(#construct)
                }
            }
        } else {
            quote!(pub fn worker(&self) -> #worker<'_, __B> { #construct })
        };
        let methods = |mode| {
            m.transactions
                .iter()
                .zip(parameters)
                .filter(|(tx, _)| {
                    // A same-named transaction remains accessible via bind or either wait view.
                    !(self.wait
                        && mode == Mode::Immediate
                        && (tx.name == "wait" || tx.name == "wait_async"))
                })
                .map(|(tx, names)| self.method(rt, m.store.definitions(), tx, names, mode))
                .collect::<TokenStream>()
        };
        let direct = methods(Mode::Immediate);
        let selectors = self.wait.then(|| {
            let view = format_ident!("{worker}View");
            let sync = methods(Mode::Wait);
            let asynchronous = methods(Mode::Async);
            quote! {
                pub struct #view<'w, 'a, const __ASYNC: __p::bool, __B: __client::WorkerBackend = __SelectedBackend>(&'w mut #worker<'a, __B>) #bounds;
                impl<'a, __B: __client::WorkerBackend> #worker<'a, __B> #bounds {
                    /// Allow the calling thread to park when the transaction requests a retry.
                    pub fn wait(&mut self) -> #view<'_, 'a, false, __B> { #view(self) }
                    /// Suspend the task when the transaction requests a retry.
                    pub fn wait_async(&mut self) -> #view<'_, 'a, true, __B> { #view(self) }
                }
                impl<'a, __B: __client::WorkerBackend> #view<'_, 'a, false, __B> #bounds { #sync }
                impl<'a, __B: __client::WorkerBackend> #view<'_, 'a, true, __B> #bounds { #asynchronous }
            }
        });
        quote! {
            #runtime
            pub struct #worker<'a, __B: __client::WorkerBackend = __SelectedBackend> #bounds {
                db: &'a #db,
                #manager
                #field
            }
            impl<__B: __client::WorkerBackend> #target #bounds { #factory }
            impl<'a, __B: __client::WorkerBackend> #worker<'a, __B> #bounds { #direct }
            #selectors
        }
    }

    fn method(
        self,
        rt: &TokenStream,
        defs: &Definitions,
        tx: &Transaction,
        names: &[Ident],
        mode: Mode,
    ) -> TokenStream {
        let name = &tx.name;
        let args = arguments(names);
        let inputs = tx.args.iter().map(|&t| local_ty(t, defs));
        let output = local_ty(tx.output, defs);
        let error = if self.grow {
            let hook = if self.wait {
                quote!(#rt::WaitRegistry<__HostWait, 0>)
            } else {
                quote!(#rt::NoWait)
            };
            quote!(__client::ExecutionError<<__Storage<__B> as #rt::segmented::WaitGrowStep<#hook>>::Failure<'a>>)
        } else {
            quote!(__client::ExecutionError)
        };
        let (receiver, worker) = match mode {
            Mode::Immediate => (quote!(&mut self), quote!(self)),
            Mode::Wait | Mode::Async => (quote!(self), quote!(self.0)),
        };
        let asynchronous = (mode == Mode::Async).then(|| quote!(async));
        let bind = quote!(self::#name::bind(__db, #(#args),*));
        let body = if self.delegate {
            self.delegated(bind, mode)
        } else {
            let run = self.direct(mode);
            quote! {
                let __call = #bind?;
                let __policy = #rt::__WORKER_POLICY.with_instruction_budget(self::#name::K);
                #run
            }
        };
        quote! {
            #[allow(clippy::too_many_arguments,non_snake_case,bindings_with_variant_name,
                reason="preserve the DSL signature")]
            pub #asynchronous fn #name(#receiver, #(#args: #inputs),*) -> __r<#output, #error> {
                let __worker = #worker;
                let __db = __worker.db;
                #body
            }
        }
    }

    fn direct(self, mode: Mode) -> TokenStream {
        let cx = quote!(&mut __worker.cx, __policy);
        let awaited = (mode == Mode::Async).then(|| quote!(.await));
        if self.grow {
            let grow = quote!(
                &__db.0,
                &__db.1,
                &mut __worker.manager,
                __client::growth_policy(SEGMENTS)
            );
            if mode == Mode::Immediate {
                return quote!(__client::grow(#grow, || __call.run(#cx)));
            }
            let method = if mode == Mode::Async {
                quote!(wait_grow_async)
            } else {
                quote!(wait_grow)
            };
            return quote!(__client::#method(#grow, __client::WAIT, || __call.request(#cx)) #awaited);
        }
        let report = if mode == Mode::Immediate {
            quote!(__call.run(#cx))
        } else {
            let method = if mode == Mode::Async {
                quote!(run_async)
            } else {
                quote!(run_wait)
            };
            quote!(__client::wait_result(__call.#method(#cx, __client::WAIT) #awaited)?)
        };
        quote!(#report.result.map_err(__client::ExecutionError::Transaction))
    }

    fn delegated(self, bind: TokenStream, mode: Mode) -> TokenStream {
        let issuer = quote!(&mut __worker.issuer);
        let growth = quote!(&mut __worker.manager, __client::growth_policy(SEGMENTS));
        let future = match (mode, self.grow) {
            (Mode::Immediate, false) => return quote!(__client::delegate::run(#issuer, #bind?)),
            (Mode::Immediate, true) => {
                return quote!(__client::delegate::grow(#issuer, __db, || #bind, #growth));
            }
            (_, false) => quote!(__client::delegate::wait(#issuer, #bind?, __client::WAIT)),
            (_, true) => {
                quote!(__client::delegate::wait_grow(#issuer, #bind?, #growth, __client::WAIT))
            }
        };
        if mode == Mode::Async {
            quote!(#future.await)
        } else {
            quote!(__client::delegate::block_on(#future))
        }
    }
}
