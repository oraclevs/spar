//! Foundation 0 runtime microbenchmarks. Run with `cargo run --release --example foundation_bench`.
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

fn median(values: &mut [u64]) -> u64 {
    values.sort_unstable();
    values[values.len() / 2]
}

fn main() {
    const ITERATIONS: usize = 20_000;
    let cases = [
        ("loop baseline", "acc = acc + 1;"),
        ("List.get", "acc = acc + list.get(index: 1).unwrap();"),
        ("List index", "acc = acc + list[1];"),
        ("List iteration", "for value in list { acc = acc + value; }"),
        ("FixedList iteration", "for value in fixed { acc = acc + value; }"),
        ("List clone", "var copy: List<int> = list; acc = acc + copy[0];"),
        ("FixedList clone", "var copy: FixedList<int, 3> = fixed; acc = acc + copy[0];"),
        ("FixedList.map", "var mapped: FixedList<int, 3> = fixed.map(transform: double); acc = acc + mapped[0];"),
        ("FixedList.filter", "var filtered: List<int> = fixed.filter(predicate: positive); acc = acc + filtered.len();"),
        ("FixedList.sorted", "var sorted: FixedList<int, 3> = fixed.sorted(); acc = acc + sorted[0];"),
        ("parse<i32>", "if \"123\".parse<i32>().unwrap() == 123i32 { acc = acc + 1; }"),
        ("parse<f64>", "if \"12.5\".parse<f64>().unwrap() > 0.0 { acc = acc + 1; }"),
        ("List.len native", "acc = acc + list.len();"),
        ("Struct create", "var value = Counter(value: i); acc = acc + value.value;"),
        ("Empty struct single", "var marker = Marker(); if marker == marker { acc = acc + 1; }"),
        ("Empty struct", "var marker = Marker(); if marker == Marker() { acc = acc + 1; }"),
        ("Struct chain", "var value = Counter(value: i).withAdded(amount: 1).withAdded(amount: 2); acc = acc + value.value;"),
        ("Struct steps", "var first = Counter(value: i); var second = first.withAdded(amount: 1); var value = second.withAdded(amount: 2); acc = acc + value.value;"),
    ];
    let engine = Engine::default();
    println!(
        "Foundation 0 runtime, release profile; {ITERATIONS} iterations; median of 5 executions"
    );
    println!("Allocations and bytes count the whole execution, including runtime startup. Compilation is excluded.");
    println!("case,elapsed_ns,allocations,allocated_bytes,ns_per_iteration");
    for (name, body) in cases {
        let source = format!(
            "#[derive(PartialEq, Eq)] struct Marker;\n\
             struct Counter {{ value: int; }};\n\
             impl Counter {{ fn withAdded(self, amount: int) -> Counter {{ return Counter(value: self.value + amount); }}; }};\n\
             fn double(value: int) -> int {{ return value * 2; }};\n\
             fn positive(value: int) -> bool {{ return value > 0; }};\n\
             fn main() -> int {{\n\
                 var list: List<int> = [3, 1, 2];\n\
                 var fixed: FixedList<int, 3> = [3, 1, 2];\n\
                 var mut acc: int = 0;\n\
                 for i in range(end: {ITERATIONS}) {{ {body} }}\n\
                 if acc < 0 {{ return 1; }}\n\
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
            "{name},{elapsed},{},{},{:.1}",
            median(&mut allocations),
            median(&mut bytes),
            elapsed as f64 / ITERATIONS as f64
        );
    }
}
