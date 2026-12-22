//! Scanner, report and parser benchmarks over a synthetic project of 5,000 source files.
//!
//! Run with `cargo bench -p envsift-core --bench scan`.

#![allow(clippy::expect_used)]

use std::fmt::Write as _;
use std::fs;
use std::hint::black_box;
use std::path::Path;

use criterion::{Criterion, criterion_group, criterion_main};
use envsift_core::fingerprint::Fingerprinter;
use envsift_core::inventory::Inventory;
use envsift_core::parser::parse;
use envsift_core::report::ReportBuilder;
use envsift_core::scanner::{ScanOptions, scan};

const DIRECTORIES: usize = 50;
const FILES_PER_DIRECTORY: usize = 100;

/// One file body per way the scanner reads code. `NAME` becomes a variable name.
const SOURCES: [(&str, &str); 11] = [
    ("ts", "export const value = process.env.NAME ?? \"\";\n"),
    ("tsx", "\"use client\";\nconst v = import.meta.env.NAME;\n"),
    (
        "mjs",
        "const env = process.env;\nconst { NAME } = env;\nenv.NAME;\n",
    ),
    (
        "js",
        "const s = z.object({ NAME: z.string() });\ns.parse(process.env);\n",
    ),
    ("jsx", "export const Nothing = () => <p>{`${1}`}</p>;\n"),
    ("py", "import os\n\nVALUE = os.getenv(\"NAME\")\n"),
    ("go", "package main\n\nvar value = os.Getenv(\"NAME\")\n"),
    ("rb", "VALUE = ENV.fetch(\"NAME\")\n"),
    (
        "sh",
        "#!/bin/sh\nLOCAL=\"$NAME\"\necho \"$LOCAL ${NAME:-x}\"\n",
    ),
    (
        "dockerfile",
        "ARG NAME\nENV A=1 \\\n    B=2\nRUN echo $NAME\n",
    ),
    (
        "yml",
        "apiVersion: v1\nkind: Pod\nspec:\n  env:\n    - name: NAME\n",
    ),
];

fn source(index: usize) -> (&'static str, String) {
    let (extension, template) = SOURCES[index % SOURCES.len()];
    let name = format!("VARIABLE_{}", index % 300);
    (extension, template.replace("NAME", &name))
}

fn write_project(root: &Path) {
    for directory in 0..DIRECTORIES {
        let path = root.join(format!("module_{directory}"));
        fs::create_dir_all(&path).expect("create a directory");
        for file in 0..FILES_PER_DIRECTORY {
            let index = directory * FILES_PER_DIRECTORY + file;
            let (extension, mut text) = source(index);
            // Pad files to a realistic size with code that mentions nothing.
            for line in 0..40 {
                let _ = writeln!(text, "// line {line} of a file without env mentions");
            }
            let file_path = path.join(format!("file_{file}.{extension}"));
            fs::write(file_path, text).expect("write a file");
        }
    }
    // Env files for the report: every scanned name documented, most of them set.
    let mut example = String::new();
    let mut local = String::new();
    for index in 0..300 {
        let _ = writeln!(example, "VARIABLE_{index}=");
        if index % 10 != 0 {
            let _ = writeln!(local, "VARIABLE_{index}=placeholder-{index}");
        }
    }
    fs::write(root.join(".env.example"), example).expect("write .env.example");
    fs::write(root.join(".env"), local).expect("write .env");
}

fn env_file(lines: usize) -> String {
    let mut text = String::new();
    for line in 0..lines {
        let _ = writeln!(text, "# comment {line}\nKEY_{line}=\"value {line}\"");
    }
    text
}

fn benchmarks(c: &mut Criterion) {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    write_project(dir.path());
    let options = ScanOptions::default();
    let mut group = c.benchmark_group("scanner");
    group.sample_size(10);
    group.bench_function("scan 5k files", |b| {
        b.iter(|| scan(black_box(dir.path()), &options).expect("scan"));
    });
    // What `envsift scan` and `envsift why` read: one walk for env files and code.
    group.bench_function("inventory 5k files", |b| {
        b.iter(|| {
            let inventory = Inventory::read(black_box(dir.path())).expect("read");
            let open = inventory.names().map(str::to_owned).collect();
            (inventory.unread().len(), inventory.needs(&open).len())
        });
    });
    group.bench_function("report 5k files", |b| {
        b.iter(|| {
            let inventory = Inventory::read(black_box(dir.path())).expect("read the project");
            ReportBuilder::new(&inventory)
                .fingerprinter(Fingerprinter::with_salt(&[7; 32]))
                .now(0)
                .build()
                .expect("build a report")
        });
    });
    group.finish();

    let text = env_file(1_000);
    c.bench_function("parse 1k entries", |b| b.iter(|| parse(black_box(&text))));
}

criterion_group!(benches, benchmarks);
criterion_main!(benches);
