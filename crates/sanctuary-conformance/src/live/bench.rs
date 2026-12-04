use super::*;
struct Metrics {
    bytes: u64,
    guide: f64,
    features: f64,
    p50: f64,
    p99: f64,
    rss: u64,
}
fn elapsed_ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}
fn measure(binary: &Path) -> Result<Metrics> {
    let fixture = Fixture::new()?;
    // Every sample launches a fresh CLI process, including config I/O, process
    // startup and exit. Median of 10 samples avoids one-off scheduler noise.
    let cold = |command: &[&str]| -> Result<f64> {
        let mut times = Vec::new();
        for _ in 0..10 {
            let mut args = command.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            args.extend(["--home".into(), path(&fixture.home)]);
            let now = Instant::now();
            let out = fixture.execute(binary, &args, SHORT)?;
            ensure!(
                out.status.success(),
                "cold-start benchmark failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            times.push(elapsed_ms(now));
        }
        times.sort_by(f64::total_cmp);
        Ok(times[5])
    };
    let guide = cold(&["guide"])?;
    let features = cold(&["features", "list"])?;
    let mut daemon = Daemon::start(&fixture, binary, "bench", &[])?;
    let mut times = Vec::with_capacity(100);
    for _ in 0..100 {
        let start = Instant::now();
        ensure!(daemon.status()?["code"] == "ok", "status benchmark failed");
        times.push(elapsed_ms(start));
    }
    times.sort_by(f64::total_cmp);
    let pid = daemon
        .child
        .as_ref()
        .context("benchmark host child missing")?
        .0
        .id();
    let output = fixture.execute(
        Path::new("/bin/ps"),
        &["-o".into(), "rss=".into(), "-p".into(), pid.to_string()],
        SHORT,
    )?;
    ensure!(output.status.success(), "ps failed");
    let rss = std::str::from_utf8(&output.stdout)?.trim().parse::<u64>()?;
    ensure!(rss > 0, "RSS is zero");
    daemon.stop()?;
    Ok(Metrics {
        bytes: fs::metadata(binary)?.len(),
        guide,
        features,
        p50: times[49],
        p99: times[98],
        rss,
    })
}
pub fn benchmark(go: Option<&Path>, rust: Option<&Path>) -> Result<()> {
    crate::harness::require_live(true, go, rust)?;
    let go = measure(go.context("--go-bin required")?)?;
    let rust = measure(rust.context("--rust-bin required")?)?;
    println!("\n| Metric | Go | Rust |\n|---|---:|---:|");
    println!("| Binary size (bytes) | {} | {} |", go.bytes, rust.bytes);
    println!(
        "| Cold start guide median (ms, 10 runs) | {:.3} | {:.3} |",
        go.guide, rust.guide
    );
    println!(
        "| Cold start features list median (ms, 10 runs) | {:.3} | {:.3} |",
        go.features, rust.features
    );
    println!(
        "| UDS status p50 (ms, 100 calls) | {:.3} | {:.3} |",
        go.p50, rust.p50
    );
    println!(
        "| UDS status p99 (ms, 100 calls) | {:.3} | {:.3} |",
        go.p99, rust.p99
    );
    println!("| Daemon RSS (KiB) | {} | {} |", go.rss, rust.rss);
    Ok(())
}
