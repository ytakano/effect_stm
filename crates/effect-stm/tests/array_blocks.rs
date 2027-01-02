//! The generated facade owns array arguments and replies, including delayed ones.
#![forbid(unsafe_code)]
#![cfg(feature = "ss-stm")]

use effect_stm::prelude::*;

stm_module! {
    pub mod packets {
        pub shared { q: Queue<[u8; 80], 2> }
        pub transaction append(v: [u8; 80]) -> u32 {
            q.push_back(v);
            q.len()
        }
        pub transaction take() -> [u8; 80] { q.pop_front() }
    }
}

#[test]
fn fixed_worker_keeps_all_narrow_elements() {
    let db = packets::new().unwrap();
    let data = core::array::from_fn(|i| 255 - i as u8);
    let mut worker = db.worker();
    assert_eq!(packets::CELLS, 162);
    assert_eq!(worker.append(data), Ok(1));
    assert_eq!(worker.take(), Ok(data));
    assert_eq!(worker.take(), Err(Failure::Empty));
}

#[cfg(feature = "alloc")]
stm_module! {
    pub mod graph {
        pub struct Site { state: u32, peer: u32 }
        pub shared { #[growable] blocks: Deque<[Site; 33], 2> }
        pub transaction put(block: [Site; 33]) -> u32 {
            blocks.push_front(block);
            blocks.len()
        }
        pub transaction take() -> [Site; 33] {
            local { data: [Site; 33] = [Site {state: 0, peer: 0}; 33] }
            check(blocks.len() > 0);
            data.copy_from(blocks.pop_back());
            data.to_array()
        }
    }
}

#[cfg(feature = "alloc")]
fn block(i: u32) -> [graph::Site; 33] {
    core::array::from_fn(|j| graph::Site {
        state: i,
        peer: j as u32,
    })
}

#[cfg(feature = "alloc")]
#[test]
fn node_reuse_preserves_blocks_with_and_without_version_groups() {
    macro_rules! exercise {
        ($db:expr) => {{
            let db = $db.unwrap();
            let mut w = db.worker().unwrap();
            for i in 0..3 {
                assert_eq!(w.put(block(i)).unwrap(), 1);
                assert_eq!(w.take().unwrap(), block(i));
            }
            assert_eq!(w.put(block(3)).unwrap(), 1);
            assert!(db.into_values().unwrap().blocks().eq([block(3)]));
        }};
    }
    exercise!(graph::new_ungrouped());
    #[cfg(feature = "version-groups")]
    exercise!(graph::Stm::new_grouped());
}

#[cfg(feature = "std")]
#[test]
fn delegated_wait_returns_the_block_published_after_growth() {
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let rt = graph::builder().waiters(1).delegation(2).build().unwrap();
    {
        let mut reader = rt.worker().unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        let mut pending = pin!(reader.wait_async().take());
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        assert_eq!(rt.worker().unwrap().put(block(7)).unwrap(), 1);
        let Poll::Ready(Ok(reply)) = pending.as_mut().poll(&mut cx) else {
            panic!("the waiting transaction must observe the published block")
        };
        assert_eq!(reply, block(7));
    }
    assert_eq!(rt.into_store().into_values().unwrap().blocks().len(), 0);
}
