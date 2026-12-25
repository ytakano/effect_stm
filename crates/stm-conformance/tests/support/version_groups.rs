// Force adjacent slots to share even when a program can write only one
// member. This exercises the backend independently of compiler inference.
pub struct Pairs;
impl stm_spi::VersionGroups for Pairs {
    const FAMILIES: &'static [stm_spi::VersionFamily] = &[stm_spi::VersionFamily {
        rows: 512,
        columns: &[(0, 2), (1, 2)],
    }];
}

pub type Grouped = stm_backends::GroupedSsStm<Pairs>;
