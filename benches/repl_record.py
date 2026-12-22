#!/usr/bin/env python3
"""Measure optimized Spar REPL submissions and Record lookups on Linux."""

import hashlib
import json
import os
from pathlib import Path
import platform
import statistics
import subprocess
import sys
import tempfile
import time


binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release/spar").resolve()
samples = 7


def run(args, source):
    started = time.perf_counter()
    result = subprocess.run(
        [str(binary), *args], input=source, text=True, capture_output=True
    )
    elapsed_ms = (time.perf_counter() - started) * 1000
    if result.returncode or result.stderr:
        raise RuntimeError(f"{args}: exit={result.returncode}: {result.stderr[:500]}")
    return elapsed_ms


def measure(args, source):
    run(args, source)
    timings = [run(args, source) for _ in range(samples)]
    return {"median_ms": round(statistics.median(timings), 3),
            "samples_ms": [round(timing, 3) for timing in timings]}


def peak_rss(source):
    with (
        tempfile.TemporaryFile(mode="w+t") as stream,
        tempfile.TemporaryFile(mode="w+t") as errors,
    ):
        stream.write(source)
        stream.seek(0)
        started = time.perf_counter()
        child = subprocess.Popen(
            [str(binary), "repl"], stdin=stream,
            stdout=subprocess.DEVNULL, stderr=errors,
        )
        _, status, usage = os.wait4(child.pid, 0)
        elapsed_ms = (time.perf_counter() - started) * 1000
        errors.seek(0)
        diagnostic = errors.read()
        if os.waitstatus_to_exitcode(status) or diagnostic:
            raise RuntimeError(f"REPL memory workload failed: {diagnostic[:500]}")
        return {"elapsed_ms": round(elapsed_ms, 3), "maxrss_kb": usage.ru_maxrss}


def record_source(expression):
    loops = 100_000
    return (
        "fn main() -> int { "
        "var payload: Record = { value: 7; }; "
        "var mut i: int = 0; var mut sum: int = 0; "
        f"while i < {loops} {{ sum = sum + {expression}; i = i + 1; }} "
        f"if sum != {loops * 7} {{ return 1; }} return 0; }};"
    )


def runtime_source(declarations, initializers, body, expected, loops=50_000):
    return (
        f"{declarations} fn main() -> int {{ {initializers} "
        "var mut i: int = 0; var mut sum: int = 0; "
        f"while i < {loops} {{ {body} i = i + 1; }} "
        f"if sum != {expected} {{ return 1; }} return 0; }};"
    )


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


cpu_model = next(
    (line.split(":", 1)[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
     if line.startswith("model name")),
    "unknown",
)
repl_sources = {
    "startup": "",
    "first_declaration": "var seed: int = 1;\n",
    "repeated_expression_20": "var seed: int = 1;\n" + "seed + 1;\n" * 20,
    "incremental_declarations_20": "".join(
        f"var v{i}: int = {i};\n" for i in range(20)
    ),
    "module_import": "use pkg std::text::{ trim };\n",
}
repl = {name: measure(["repl"], source) for name, source in repl_sources.items()}
memory = {
    "repeated_expression_100": peak_rss(
        "var seed: int = 1;\n" + "seed + 1;\n" * 100
    ),
    "repeated_expression_500": peak_rss(
        "var seed: int = 1;\n" + "seed + 1;\n" * 500
    ),
    "incremental_declarations_100": peak_rss(
        "".join(f"var v{i}: int = {i};\n" for i in range(100))
    ),
    "incremental_declarations_500": peak_rss(
        "".join(f"var v{i}: int = {i};\n" for i in range(500))
    ),
}
with tempfile.TemporaryDirectory(prefix="spar-record-bench-") as directory:
    records = {}
    for name, expression in {
        "constant": "7",
        "field": "payload.value.asInt()",
        "get": 'payload.get(key: "value").unwrap().asInt()',
    }.items():
        source = Path(directory) / f"{name}.spar"
        source.write_text(record_source(expression))
        records[name] = measure(["exec", str(source)], "")

    loops = 50_000
    triangular = loops * (loops - 1) // 2
    doubled = loops * (loops + 1)
    functions = (
        "fn inc(value: int) -> int { return value + 1; }; "
        "fn twice(value: int) -> int { return value * 2; }; "
    )
    workloads = {
        "nested_calls": runtime_source(
            functions, "", "sum = sum + twice(value: inc(value: i));", doubled
        ),
        "pipeline_calls": runtime_source(
            functions, "", "sum = sum + (i | inc() | twice());", doubled
        ),
        "local_bindings": runtime_source(
            "", "", "var value: int = i + 1; sum = sum + value * 2;", doubled
        ),
        "scope_expression": runtime_source(
            "", "", "sum = sum + scope { var value: int = i + 1; value * 2 };", doubled
        ),
        "primitive_list": runtime_source(
            "", "var values: List<int> = [1, 2, 3, 4];",
            "sum = sum + values.get(index: i % 4).unwrap();", loops * 5 // 2
        ),
        "generic_union": runtime_source(
            "typeDef Mixed = int | string; fn identity<T>(value: T) -> T { return value; }; ",
            "", "var value: Mixed = identity<int>(value: i); sum = sum + (value as int);",
            triangular,
        ),
        "dynamic_extract": runtime_source(
            "", "var value: Dynamic = 7;",
            "sum = sum + value.tryAs<int>().unwrap();", loops * 7
        ),
        "function_calls": runtime_source(
            functions, "", "sum = sum + inc(value: i);", loops * (loops + 1) // 2
        ),
    }
    runtime = {}
    compiler_check = {}
    for name, code in workloads.items():
        source = Path(directory) / f"{name}.spar"
        source.write_text(code)
        runtime[name] = measure(["exec", str(source)], "")
        if name in {"nested_calls", "pipeline_calls", "local_bindings", "scope_expression", "generic_union"}:
            compiler_check[name] = measure(["check", str(source)], "")

print(json.dumps({
    "binary": str(binary),
    "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
    "binary_mtime_ns": binary.stat().st_mtime_ns,
    "git_head": git("rev-parse", "HEAD"),
    "git_dirty_paths": len(git("status", "--porcelain").splitlines()),
    "system": platform.platform(),
    "cpu_model": cpu_model,
    "python": platform.python_version(),
    "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
    "build_command": "cargo build --release",
    "benchmark_command": f"python3 benches/repl_record.py {binary}",
    "sample_count": samples,
    "warmup_count": 1,
    "repl": repl,
    "memory": memory,
    "record_100000_lookups": records,
    "runtime_50000_iterations": runtime,
    "compiler_check": compiler_check,
}, indent=2))
