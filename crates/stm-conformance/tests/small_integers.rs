//! The same arithmetic source is expanded and interpreted in both dialects.
#![forbid(unsafe_code)]

use std::num::NonZeroU32;
use stm::{Error, Fault, Policy, containers::Failure};
use stm_backends::GlobalLock;
use stm_reference::{
    Input, Output, Store,
    containers::{Failure as RefFailure, Model, Value},
};

#[path = "support/after_write.rs"]
mod after_write;
#[path = "small_integers/arithmetic.rs"]
mod arithmetic;
#[path = "support/backends.rs"]
mod backends;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "sequential/inspect.rs"]
mod inspect;
#[path = "small_integers/storage.rs"]
mod storage;
