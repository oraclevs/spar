//! Time Module runtime benchmarks. Run with an explicit 2.0 package root in release mode.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use spar::Engine;

struct CountingAllocator;
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static ALLOCATED_BYTES: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn median(values: &mut [u64; 5]) -> u64 {
    values.sort_unstable();
    values[2]
}

fn main() {
    let cases = [
        ("loop baseline", 5_000, "acc = acc + 1;"),
        ("Timestamp.now", 5_000, "var value = Timestamp.now().unwrap(); acc = acc + value.unixSeconds();"),
        ("Instant.now/elapsed", 5_000, "var value = Instant.now(); acc = acc + value.elapsed().unwrap().inNanoseconds();"),
        ("Date.new", 5_000, "var value = Date.new(year: 2024, month: 2, day: 29).unwrap(); if value.toString() == \"2024-02-29\" { acc = acc + 1; }"),
        ("Timestamp conversion", 5_000, "var value = Timestamp.fromUnixMilliseconds(value: -1).unwrap(); acc = acc + value.unixMilliseconds().unwrap();"),
        ("Date.parse", 5_000, "var value = Date.parse(text: \"2024-02-29\").unwrap(); if value.toString() == \"2024-02-29\" { acc = acc + 1; }"),
        ("Timestamp parse/format", 5_000, "var value = Timestamp.parse(text: \"2024-01-01T00:00:00Z\").unwrap(); if value.formatRfc3339().unwrap() == \"2024-01-01T00:00:00Z\" { acc = acc + 1; }"),
        ("Timezone conversion", 5_000, "var value = fixed.inTimeZone(zone: zone).local().unwrap(); if value.date.toString() == \"2024-01-01\" { acc = acc + 1; }"),
        ("Duration arithmetic", 5_000, "var value = duration.checkedAdd(other: duration).unwrap(); acc = acc + value.inMilliseconds();"),
        ("Zero timer", 1_000, "var done = await sleep(duration: Duration.nanoseconds(value: 0).unwrap()); if done.unwrap() { acc = acc + 1; }"),
    ];
    let engine = Engine::default();
    println!("Time Module runtime; Cargo release; median of 5 executions; compilation excluded");
    println!("case,iterations,elapsed_ns,allocations,allocated_bytes,ns_per_iteration");
    for (name, iterations, body) in cases {
        let source = format!(
            "use pkg std::time::{{Date, Duration, Instant, TimeZone, Timestamp, sleep}};\n\
             async fn main() -> int {{\n\
                 var zone = TimeZone.load(name: \"Asia/Tokyo\").unwrap();\n\
                 var fixed = Timestamp.parse(text: \"2024-01-01T00:00:00Z\").unwrap();\n\
                 var duration = Duration.seconds(value: 2).unwrap();\n\
                 var mut acc: int = 0;\n\
                 for i in range(end: {iterations}) {{ {body} }}\n\
                 return 0;\n\
             }};"
        );
        let program = engine
            .compile_source(&source)
            .unwrap_or_else(|errors| panic!("{name}: {errors:#?}"));
        assert_eq!(engine.execute_compiled(&program).unwrap().exit_status, 0);
        let mut times = [0; 5];
        let mut allocations = [0; 5];
        let mut bytes = [0; 5];
        for sample in 0..5 {
            ALLOCATIONS.store(0, Ordering::Relaxed);
            ALLOCATED_BYTES.store(0, Ordering::Relaxed);
            let start = Instant::now();
            let outcome = engine.execute_compiled(&program).unwrap();
            times[sample] = start.elapsed().as_nanos() as u64;
            allocations[sample] = ALLOCATIONS.load(Ordering::Relaxed);
            bytes[sample] = ALLOCATED_BYTES.load(Ordering::Relaxed);
            assert_eq!(outcome.exit_status, 0);
        }
        let elapsed = median(&mut times);
        println!(
            "{name},{iterations},{elapsed},{},{},{:.1}",
            median(&mut allocations),
            median(&mut bytes),
            elapsed as f64 / iterations as f64
        );
    }
}
