// Keep the direct and differential comparisons on the same backend matrix.
// Global Lock has no version word and runs only once.
macro_rules! for_backends {
    // Retain the seven-backend matrix for historical measurement programs.
    (segmented $backend:ident => $check:expr) => {{
        backends::for_backends!(fixed $backend => $check);
    }};
    (fixed $backend:ident => $check:expr) => {{
        backends::for_backends!($backend => $check);
        { type $backend = stm_backends::SsStm; $check; }
        { type $backend = stm_backends::SsStmBase; $check; }
        #[cfg(feature = "version64")]
        {
            { type $backend = stm_backends::SsStmWide; $check; }
            { type $backend = stm_backends::SsStmBaseWide; $check; }
        }
    }};
    ($backend:ident => $check:expr) => {{
        macro_rules! run {
            ($ty:ty) => {{
                type $backend = $ty;
                $check;
            }};
        }
        run!(stm_backends::GlobalLock);
        run!(stm_backends::Tl2);
        run!(stm_backends::Dctl);
        run!(stm_backends::Dcotl);
        run!(stm_backends::TwoPlsf);
        run!(stm_backends::Multiverse);
        run!(stm_backends::Norec);
        #[cfg(feature = "version64")]
        {
            run!(stm_backends::Tl2Wide);
            run!(stm_backends::DctlWide);
            run!(stm_backends::DcotlWide);
            run!(stm_backends::TwoPlsfWide);
            run!(stm_backends::MultiverseWide);
            run!(stm_backends::NorecWide);
        }
    }};
}

pub(crate) use for_backends;
