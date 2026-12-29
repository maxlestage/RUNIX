//! The reports the real tools wrote: Criterion, `go test -bench`, hyperfine 1 and 2,
//! pytest-benchmark, Google Benchmark, JMH, BenchmarkDotNet (without the list of all it
//! measured), Vitest 3 and 5; k6, Locust and autocannon (a load on a local web server).

use runix_tests::measures::{Measures, parse};

fn read(file: &str) -> Measures {
    let path = format!("{}/tests/measures/{file}", env!("CARGO_MANIFEST_DIR"));
    parse(&std::fs::read_to_string(path).unwrap(), &["/tmp/shop"]).unwrap()
}

#[test]
fn the_reports_of_the_tools_are_read() {
    for (file, tool, told) in [
        (
            "criterion.txt",
            "cargo bench",
            &["sizes/10: 7 ns", "sizes/100: 42 ns", "sum of 1000: 300 ns"][..],
        ),
        (
            "go.txt",
            "go test",
            &[
                "shop.BenchmarkSizes/large: 87.2 ns",
                "shop.BenchmarkSizes/large (B/op): 64 B/op",
                "shop.BenchmarkSizes/large (allocs/op): 1 allocs/op",
                "shop.BenchmarkSizes/small: 45.0 ns",
                "shop.BenchmarkSizes/small (B/op): 64 B/op",
                "shop.BenchmarkSizes/small (allocs/op): 1 allocs/op",
                "shop.BenchmarkSum: 289 ns",
                "shop.BenchmarkSum (B/op): 0 B/op",
                "shop.BenchmarkSum (allocs/op): 0 allocs/op",
            ],
        ),
        (
            "hyperfine-1.json",
            "hyperfine",
            &["sleep 0.01: ", "true: 4.01 ms"],
        ),
        (
            "hyperfine-2.json",
            "hyperfine",
            &["sleep 0.01: 11.3 ms", "true: 739 µs"],
        ),
        (
            "pytest.json",
            "pytest-benchmark",
            &["test_shop.py::test_sum: 585 ns"],
        ),
        ("google.json", "Google Benchmark", &["sum_of_100: 647 ns"]),
        (
            "jmh.json",
            "JMH",
            &[
                "acme.SumBench.each (n=10): 3.36 ns",
                "acme.SumBench.each (n=100): 27.1 ns",
                "acme.SumBench.perSecond (n=10): 318704911 ops/s",
                "acme.SumBench.perSecond (n=100): 33272794 ops/s",
            ],
        ),
        (
            "k6.json",
            "k6",
            &[
                "checks: 1",
                "http_req_duration median: 3.73 ms",
                "http_req_duration p95: 8.21 ms",
                "http_req_failed: 0",
                "http_reqs: 451 /s",
                "iteration_duration median: ",
                "iteration_duration p95: ",
                "iterations: 451 /s",
            ],
        ),
        (
            "benchmarkdotnet.json",
            "BenchmarkDotNet",
            &[
                "Shop.Sum.Linq(N: 10): 4.65 ns",
                "Shop.Sum.Linq(N: 10) (B/op): 0 B/op",
                "Shop.Sum.Linq(N: 100): 9.78 ns",
                "Shop.Sum.Linq(N: 100) (B/op): 0 B/op",
                "Shop.Sum.Text(N: 10): 112 ns",
                "Shop.Sum.Text(N: 10) (B/op): 96 B/op",
                "Shop.Sum.Text(N: 100): 992 ns",
                "Shop.Sum.Text(N: 100) (B/op): 632 B/op",
            ],
        ),
        (
            "vitest-3.json",
            "Vitest",
            &[
                "src/sum.bench.js > sum > for of: ",
                "src/sum.bench.js > sum > reduce: ",
            ],
        ),
        (
            "vitest-5.json",
            "Vitest",
            &[
                "src/sum.bench.js > sum > of a list > for of: ",
                "src/sum.bench.js > sum > of a list > reduce: ",
                "src/sum.bench.js > sum > sort > a copy: ",
            ],
        ),
        (
            "locust.json",
            "Locust",
            &[
                "GET /: 717 /s",
                "GET / failed: 0",
                "GET / median: 1 ms",
                "GET / p95: 2 ms",
                "GET /bad: 708 /s",
                "GET /bad failed: 1",
                "GET /bad median: 1 ms",
                "GET /bad p95: 2 ms",
            ],
        ),
        (
            "autocannon.json",
            "autocannon",
            &["/: 49840 /s", "/ failed: 0", "/ median: 0", "/ p97.5: 0"],
        ),
    ] {
        let measures = read(file);
        assert!(measures.tools.contains(tool), "{:?}", measures.tools);
        let all: Vec<String> = (measures.list.iter())
            .map(|m| format!("{}: {}", m.name, m.told()))
            .collect();
        assert_eq!(all.len(), told.len(), "{file}: {all:#?}");
        for (one, told) in all.iter().zip(told) {
            assert!(one.starts_with(told), "{file}: {one}, not {told}");
        }
        for m in &measures.list {
            let more = ["perSecond", "checks", "http_reqs", "iterations"]
                .iter()
                .any(|n| m.name.contains(n))
                || m.unit == "/s";
            assert_eq!(m.more_is_better, more, "{}", m.name);
        }
    }
}
