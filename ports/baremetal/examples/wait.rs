fn main() {
    #[cfg(feature = "global-try")]
    assert!(stm_baremetal::wait_global());
    #[cfg(feature = "tl2-bounded")]
    assert!(stm_baremetal::events::trial::<stm_backends::Tl2>().unwrap());
    #[cfg(feature = "norec-bounded")]
    assert!(stm_baremetal::events::trial::<stm_backends::Norec>().unwrap());
}
