//! Check both ownership graphs from the stopped physical image. All indices
//! originating in an image are range checked before dereferencing.
use super::*;
use header::*;

pub(super) fn initial_ids(c: &Condition) -> std::ops::RangeInclusive<u32> {
    1..=if c.kind == Kind::Steady {
        255 - c.initial_free as u32
    } else {
        191
    }
}

pub(super) fn stacks(c: &Condition) -> [Vec<u32>; 7] {
    let mut result: [Vec<u32>; 7] = Default::default();
    for (i, id) in initial_ids(c).enumerate() {
        result[i % c.requests.len().max(1)].push(id);
    }
    result
}

// Setup is quiescent. A sequence of small aborted reads avoids sizing an
// extra log for all 2,574 slots and never publishes data.
pub(super) fn snapshot<B: SegmentedBackend, M: SegmentedPolicy, const N: usize>(
    db: &Db<B, M, N>,
    policy: Policy,
) -> Result<Value> {
    let k = db.storage_info().map_err(|e| anyhow!("{e:?}"))?.published;
    let len = N + layout(policy).segment_words() * k;
    let mut scratch = B::scratch::<34, 15>();
    let mut words = Vec::with_capacity(len);
    // A fresh DCTL reader may meet the setup writer at the same tick.
    // That conflict advances the clock. Repeat the failed chunk just once.
    let mut retry = B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-");
    for base in (0..len).step_by(32) {
        loop {
            let result = (|| {
                let mut tx = db.begin(&mut scratch)?;
                let result = (base..len.min(base + 32)).try_for_each(|slot| {
                    tx.read(slot)
                        .map(|v| words.push(v))
                        .map_err(stm::spi::BeginError::Fault)
                });
                tx.abort();
                result
            })();
            match result {
                Ok(()) => break,
                Err(stm::spi::BeginError::Fault(stm::Fault::Conflict(
                    stm::ConflictReason::Read,
                ))) if retry => {
                    retry = false;
                    words.truncate(base);
                }
                Err(e) => bail!("quiescent snapshot: {e:?}"),
            }
        }
    }
    ensure!(
        bytes(&words, USED_BYTES) == Db::<B, M, N>::budget_for(k).unwrap(),
        "initial budget"
    );
    Ok(json!({"initial":words}))
}

fn bytes(image: &[u32], at: usize) -> u64 {
    u64::from(image[at]) | (u64::from(image[at + 1]) << 32)
}

pub(super) fn finish<B: SegmentedBackend, M: SegmentedPolicy, const N: usize>(
    db: Db<B, M, N>,
) -> Result<Value> {
    let info = db.storage_info().map_err(|e| anyhow!("{e:?}"))?;
    ensure!(info.retiring_bytes == 0, "leaked retirement");
    let (prefix, tail) = db.into_values().map_err(|e| anyhow!("{e:?}"))?;
    ensure!(
        bytes(&prefix, USED_BYTES)
            == Db::<B, M, N>::budget_for_state(info.high_water, info.published, false).unwrap(),
        "final budget"
    );
    Ok(json!(prefix.into_iter().chain(tail).collect::<Vec<_>>()))
}

pub(super) fn initial(job: Job<'_>, value: &Value) -> Result<()> {
    let c = &job.group.condition;
    let words: Vec<u32> = serde_json::from_value(value["initial"].clone())?;
    let k = if c.kind == Kind::Grow { 3 } else { 4 };
    validate(
        job.policy,
        &words,
        &stacks(c),
        k,
        initial_ids(c).count() + 1,
    )?;
    ensure!(words[FREE] as usize == c.initial_free, "initial free");
    let grew = u32::from(c.kind == Kind::Trim);
    ensure!(
        words[EPOCH] == grew && words[TABLE_GENERATION] == grew,
        "setup publication"
    );
    if job.policy == Policy::WorkerFreeList && c.kind == Kind::Steady {
        ensure!(words[HEAD] == 0, "worker zero must exhaust its list");
    }
    if c.kind == Kind::Trim {
        let shape = layout(job.policy);
        for n in 193..=256 {
            ensure!(
                words[shape.state(shape.header_words(), n).unwrap()] == 0,
                "nonempty trim tail"
            );
        }
    }
    Ok(())
}

pub(super) fn terminal(
    job: Job<'_>,
    value: &Value,
    stacks: &[Vec<u32>; 7],
    k: usize,
    pushes: usize,
) -> Result<Vec<u32>> {
    let words = serde_json::from_value::<Vec<u32>>(value.clone())?;
    validate(
        job.policy,
        &words,
        stacks,
        k,
        initial_ids(&job.group.condition).count() + 1 + pushes,
    )?;
    Ok(words)
}

fn validate(
    policy: Policy,
    words: &[u32],
    stacks: &[Vec<u32>; 7],
    k: usize,
    allocations: usize,
) -> Result<()> {
    let shape = layout(policy);
    let n = shape.header_words();
    let count = k * 64;
    ensure!(
        words.len() == n + k * shape.segment_words(),
        "bad physical image size"
    );
    ensure!(
        words[PUBLISHED] as usize == k
            && words[TAIL] == 0
            && words[RESERVED] == 0
            && bytes(words, RESERVED_BYTES) == 0
            && bytes(words, header::BUDGET) == super::BUDGET
            && bytes(words, USED_BYTES) <= super::BUDGET,
        "bad pool header"
    );
    let mut seen = [false; 257];
    let mut claim = |r: u32, live: bool| -> Result<usize> {
        let number = r & 511;
        ensure!(
            (1..=count as u32).contains(&number) && !seen[number as usize],
            "duplicate or invalid node"
        );
        seen[number as usize] = true;
        let slot = shape.state(n, number).unwrap();
        let state = words[slot];
        if live {
            ensure!(
                r >= 512 && state == (r >> 9) * 2 + 1,
                "stale reference or free node"
            );
        } else {
            ensure!(r == number && state & 1 == 0, "invalid free node");
        }
        Ok(slot)
    };
    let root = claim(words[ROOT], true)?;
    ensure!(
        words[ROOT] == 513 && words[root + 1] == 0,
        "invalid permanent root"
    );
    for (worker, stack) in stacks.iter().enumerate() {
        let mut reference = words[root + 2 + worker];
        for &expected in stack.iter().rev() {
            let s = claim(reference, true)?;
            ensure!(
                words[s + 1] == expected && words[s + 3..=s + 8] == [0; 6],
                "wrong reachable ID or extra links"
            );
            reference = words[s + 2];
        }
        ensure!(reference == 0, "unexpected stack suffix");
    }
    let free = words[FREE] as usize;
    ensure!(
        free + 1 + stacks.iter().map(Vec::len).sum::<usize>() == count,
        "free count"
    );
    if !matches!(policy, Policy::FreeList | Policy::WorkerFreeList) {
        ensure!(words[HEAD] == 0, "unexpected list head");
    }
    match policy {
        Policy::FreeList | Policy::WorkerFreeList => {
            let lists = if policy == Policy::FreeList { 1 } else { 7 };
            for list in 0..lists {
                let mut number = words[shape.head(0, list).unwrap()];
                while number != 0 {
                    let s = claim(number, false)?;
                    ensure!((number - 1) % lists == list, "wrong list");
                    number = words[s + 8];
                }
            }
        }
        Policy::Indexed => {
            for i in 0..count {
                let number = words[shape.index(n, i as u32).unwrap()];
                if i < free {
                    claim(number, false)?;
                } else {
                    ensure!(number == 0, "index beyond free prefix");
                }
            }
        }
        Policy::Bitmap | Policy::HierarchicalBitmap => {
            let mut summary = 0;
            for q in 0..(count / 32) as u32 {
                let bits = words[shape.word(n, 0, q).unwrap()];
                if bits != 0 {
                    summary |= 1 << q;
                }
                for b in 0..32 {
                    if bits & (1 << b) != 0 {
                        claim(q * 32 + b + 1, false)?;
                    }
                }
            }
            if policy == Policy::HierarchicalBitmap {
                ensure!(
                    words[shape.word(n, 1, 0).unwrap()] == summary,
                    "invalid upper bitmap"
                );
            }
        }
    }
    ensure!(seen[1..=count].iter().all(|v| *v), "unreachable node");
    let mut generations = 0u64;
    for number in 1..=count as u32 {
        let state = words[shape.state(n, number).unwrap()];
        ensure!(state >> 1 <= u32::MAX >> 9, "generation overflow");
        generations += u64::from(state >> 1);
    }
    ensure!(
        generations == allocations as u64,
        "generation count mismatch"
    );
    Ok(())
}
