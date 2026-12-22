//! Independent replay on the raw input image. Every fixed request must commit.
use super::{Details, Record};
use crate::input::{HEAD, Input, N, Operation, RING_LEN, TAIL, Workload};
use anyhow::{Context, Result, bail, ensure};

pub(super) fn replay(input: &Input, workload: Workload, details: Option<&Details>) -> Result<()> {
    ensure!(input.initial.len() == N, "wrong image length");
    let [stream] = input.streams.as_slice() else {
        bail!("expected one stream")
    };
    ensure!(
        stream.worker == 0 && !stream.requests.is_empty(),
        "invalid worker or empty input"
    );
    if let Some(details) = details {
        ensure!(details.len() == stream.requests.len(), "wrong result count");
    }
    let mut image = input.initial.clone();
    for (index, &op) in stream.requests.iter().enumerate() {
        let value = step(workload, op, &mut image).with_context(|| format!("request {index}"))?;
        if let Some(details) = details {
            let expected = Record {
                index,
                kind: op.kind(),
                result: Ok(value),
                attempts: 1,
                conflicts: 0,
            };
            ensure!(
                details.records[index] == expected,
                "unexpected report at request {index}"
            );
        }
    }
    if let Some(details) = details {
        ensure!(details.final_state == image, "unexpected final image");
    }
    Ok(())
}

fn link(node: u32) -> Result<usize> {
    ensure!((1..=32).contains(&node), "invalid node");
    Ok(2 * node as usize)
}

fn step(workload: Workload, op: Operation, image: &mut [u32]) -> Result<u32> {
    use Operation::*;
    match (workload, op) {
        (Workload::Transfer, Transfer(a, b, amount)) if a < N && b < N && a != b => {
            image[a] = image[a].checked_sub(amount).context("insufficient funds")?;
            image[b] = image[b].checked_add(amount).context("transfer overflow")?;
            Ok(image[a])
        }
        (Workload::BitFlip, BitFlip(0, bit @ 0..=31)) => {
            let old = image[0];
            image[0] ^= 1 << bit;
            Ok((old >> bit) & 1)
        }
        (Workload::ArraySum8, Sum8(base)) if base <= N - 8 && base.is_multiple_of(8) => image
            [base..base + 8]
            .iter()
            .copied()
            .try_fold(0u32, u32::checked_add)
            .context("sum overflow"),
        (Workload::Ring, Enqueue(0, HEAD, TAIL, id)) => {
            let t = image[TAIL] as usize;
            ensure!(t < RING_LEN, "invalid tail");
            let next = (t + 1) % RING_LEN;
            ensure!(
                (image[HEAD] as usize) < RING_LEN && next != image[HEAD] as usize,
                "invalid enqueue"
            );
            image[t] = id;
            image[TAIL] = next as u32;
            Ok(t as u32)
        }
        (Workload::Ring, Dequeue(0, HEAD, TAIL)) => {
            let h = image[HEAD] as usize;
            ensure!(
                h < RING_LEN && (image[TAIL] as usize) < RING_LEN && image[HEAD] != image[TAIL],
                "invalid dequeue"
            );
            image[HEAD] = ((h + 1) % RING_LEN) as u32;
            Ok(image[h])
        }
        (Workload::List8, Contains8(0, key @ 0..=8)) => {
            let mut node = image[0];
            for _ in 0..8 {
                if node == 0 {
                    return Ok(0);
                }
                let next = link(node)?;
                if image[next - 1] == key {
                    return Ok(1);
                }
                node = image[next];
            }
            ensure!(node == 0, "list too long");
            Ok(0)
        }
        (Workload::List8, SwapFront(0)) => {
            let first = image[0];
            let i = link(first)?;
            let second = image[i];
            let j = link(second)?;
            ensure!(first != second, "self link");
            image[0] = second;
            image[i] = image[j];
            image[j] = first;
            Ok(1)
        }
        _ => bail!("invalid workload or request"),
    }
}
