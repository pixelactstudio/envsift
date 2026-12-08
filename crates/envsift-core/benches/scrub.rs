//! Scrubber throughput: the cost `envsift exec` and `envsift mask` add to a command's output.
//!
//! Run with `cargo bench -p envsift-core --bench scrub`.

#![allow(clippy::expect_used)]

use std::fmt::Write as _;
use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use envsift_core::scrub::Scrubber;

/// Variables hidden by the scrubber, like a typical project's `.env`.
const VARIABLES: usize = 50;
/// Size of the output that runs through the scrubber.
const OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// Read size of the output pumps in `envsift exec` and `envsift mask`.
const CHUNK_BYTES: usize = 64 * 1024;

/// Placeholder values, built at run time so nothing here looks like a credential.
fn values() -> Vec<(String, String)> {
    (0..VARIABLES)
        .map(|index| {
            let name = format!("VARIABLE_{index}");
            let value = format!("placeholder-{index:03}-{}", "x".repeat(24));
            (name, value)
        })
        .collect()
}

/// Log-like output where one line in a hundred prints a value.
fn output(values: &[(String, String)]) -> Vec<u8> {
    let mut text = String::with_capacity(OUTPUT_BYTES + 256);
    let mut line = 0;
    while text.len() < OUTPUT_BYTES {
        if line % 100 == 0 {
            let (_, secret) = &values[(line / 100) % values.len()];
            let _ = writeln!(text, "[{line:08}] connecting with {secret}");
        } else {
            let _ = writeln!(text, "[{line:08}] GET /api/items?page={line} 200 in 12ms");
        }
        line += 1;
    }
    text.into_bytes()
}

fn build(variables: &[(String, String)]) -> Scrubber {
    let pairs = variables
        .iter()
        .map(|(name, secret)| (name.as_str(), secret.as_str()));
    Scrubber::new(pairs).expect("build the scrubber")
}

fn benchmarks(c: &mut Criterion) {
    let values = values();
    let scrubber = build(&values);
    let input = output(&values);
    let bytes = u64::try_from(input.len()).unwrap_or(u64::MAX);

    let mut group = c.benchmark_group("scrubber");
    group.throughput(Throughput::Bytes(bytes));
    group.bench_function("scrub 4 MiB at once", |b| {
        b.iter(|| scrubber.scrub(black_box(&input)));
    });
    group.bench_function("scrub 4 MiB in 64 KiB chunks", |b| {
        let mut sink = Vec::with_capacity(input.len());
        b.iter(|| {
            sink.clear();
            let mut stream = scrubber.stream();
            for chunk in black_box(&input).chunks(CHUNK_BYTES) {
                stream.push(chunk, &mut sink);
            }
            stream.finish(&mut sink);
            sink.len()
        });
    });
    group.finish();

    c.bench_function("build a scrubber for 50 variables", |b| {
        b.iter(|| build(black_box(&values)));
    });
}

criterion_group!(benches, benchmarks);
criterion_main!(benches);
