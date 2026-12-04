#![forbid(unsafe_code)]
use anyhow::Result;
use sanctuary_conformance::{core_vectors, harness::*, live, shell};
fn main() -> std::process::ExitCode {
    match run() {
        Ok(failed) => std::process::ExitCode::from(u8::from(failed)),
        Err(e) => {
            eprintln!("{e:#}");
            std::process::ExitCode::from(1)
        }
    }
}
fn run() -> Result<bool> {
    let opts = Options::parse(std::env::args().skip(1))?;
    let shell_selected = opts.suite != "core";
    if shell_selected
        || opts.bench
        || std::env::var("SANCTUARY_REQUIRE_LIVE").ok().as_deref() == Some("1")
    {
        require_live(
            std::env::var("SANCTUARY_REQUIRE_LIVE").ok().as_deref() == Some("1") || opts.bench,
            opts.go.as_deref(),
            opts.rust.as_deref(),
        )?;
    }
    let dir = resolve_vectors(opts.vectors.as_deref())?;
    let mut counts = [[0usize; 3]; 2];
    if opts.suite != "shell" {
        for v in load_suite(&dir, "CONF-006", "CONF-006-core-fsm.json", 18, "CORE")?.vectors {
            report(&v.id, Backend::Live, core_vectors::check(&v), &mut counts);
        }
    }
    if shell_selected {
        for v in load_suite(
            &dir,
            "CONF-007",
            "CONF-007-rust-shell-interop.json",
            10,
            "SHELL",
        )?
        .vectors
        {
            if v.id == "SHELL-V01" || v.id == "SHELL-V02" {
                let result = if v.id == "SHELL-V01" {
                    shell::wire_parity()
                } else {
                    shell::store_durability()
                };
                report(&v.id, Backend::Live, result, &mut counts);
            } else if executable(opts.rust.as_deref())
                && (v.id != "SHELL-V10" || executable(opts.go.as_deref()))
            {
                let result = live::run_vector(&v.id, opts.rust.as_deref(), opts.go.as_deref());
                report(&v.id, Backend::Live, result, &mut counts);
            } else {
                println!(
                    "{}",
                    vector_line(
                        &v.id,
                        Backend::Mock,
                        "SKIP",
                        "live binaries unavailable; no mock assertion executed"
                    )
                );
                counts[1][2] += 1;
            }
        }
    }
    for (i, b) in [Backend::Live, Backend::Mock].into_iter().enumerate() {
        if counts[i].iter().sum::<usize>() > 0 {
            println!(
                "{}",
                summary_line(b, counts[i][0], counts[i][1], counts[i][2])
            );
        }
    }
    if opts.bench {
        live::benchmark(opts.go.as_deref(), opts.rust.as_deref())?;
    }
    Ok(counts
        .iter()
        .any(|c| c[1] > 0 || (!opts.allow_skip && c[2] > 0)))
}
fn report(id: &str, backend: Backend, result: Result<()>, counts: &mut [[usize; 3]; 2]) {
    let i = usize::from(backend == Backend::Mock);
    match result {
        Ok(()) => {
            counts[i][0] += 1;
            println!("{}", vector_line(id, backend, "PASS", ""));
        }
        Err(e) => {
            counts[i][1] += 1;
            println!("{}", vector_line(id, backend, "FAIL", &format!("{e:#}")));
        }
    }
}
