//! Report static layouts separately from runtime stack observations.
use stm::Backend;
use stm_backends::v32::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
use stm_backends::{DcotlWide, DctlWide, MultiverseWide, NorecWide, Tl2Wide, TwoPlsfWide};
use stm_workloads::{bank, explicit::batch};

struct Layout {
    backend: &'static str,
    version: String,
    writer: String,
}

impl Layout {
    fn row<T>(&self, kind: &str, n: Option<usize>, capacity: Option<(usize, usize)>) {
        let n = n.map(|n| n.to_string()).unwrap_or_default();
        let rw = capacity
            .map(|(r, w)| format!("{r},{w}"))
            .unwrap_or_else(|| ",".into());
        println!(
            "{},{},{},{kind},{n},{rw},{},{}",
            self.backend,
            self.version,
            self.writer,
            size_of::<T>(),
            align_of::<T>()
        );
    }

    fn worker<B: Backend, const R: usize, const W: usize>(&self) {
        let capacity = Some((R, W));
        self.row::<bank::Context<B, R, W>>("context", None, capacity);
        self.row::<B::Scratch<R, W>>("scratch", None, capacity);
        self.row::<B::Tx<'static, 1024, R, W>>("tx", Some(1024), capacity);
    }
}

fn measure<B: Backend>(version: Option<u32>, writer: Option<u32>) {
    let layout = Layout {
        backend: B::ID,
        version: version.map(|v| v.to_string()).unwrap_or_default(),
        writer: writer.map(|v| v.to_string()).unwrap_or_default(),
    };
    layout.row::<B::Store<64>>("store", Some(64), None);
    layout.row::<B::Store<256>>("store", Some(256), None);
    layout.row::<B::Store<1024>>("store", Some(1024), None);
    layout.worker::<B, 8, 4>();
    layout.worker::<B, 16, 8>();
    layout.worker::<B, 17, 8>();
    layout.worker::<B, 16, 16>();
    layout.row::<batch::Context<B, 16, 16>>("batch_context", None, Some((16, 16)));
}

fn main() {
    println!("backend,version_bits,writer_id_bits,kind,n,r,w,bytes,alignment");
    measure::<GlobalLock>(None, None);
    measure::<Tl2>(Some(32), None);
    measure::<Norec>(Some(32), None);
    measure::<Dctl>(Some(32), Some(Dctl::WRITER_ID_BITS));
    measure::<Dcotl>(Some(32), Some(Dcotl::WRITER_ID_BITS));
    measure::<TwoPlsf>(Some(32), None);
    measure::<Multiverse>(Some(32), None);
    measure::<Tl2Wide>(Some(64), None);
    measure::<NorecWide>(Some(64), None);
    measure::<DctlWide>(Some(64), Some(DctlWide::WRITER_ID_BITS));
    measure::<DcotlWide>(Some(64), Some(DcotlWide::WRITER_ID_BITS));
    measure::<TwoPlsfWide>(Some(64), None);
    measure::<MultiverseWide>(Some(64), None);
}
