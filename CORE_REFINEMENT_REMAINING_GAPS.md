# Core refinement remaining gaps

These are the confirmed limits after final validation. All mandatory acceptance rows pass; the matrix records their test evidence.

## Qualified imported constants in fixed lengths

An imported constant works when selected by name, but a module-qualified value does not resolve as a `FixedList` length. Reproduce with these files:

```spar
// lengths.spar
export const WIDTH: int = 2;
```

```spar
// main.spar
use mod lengths as l;
fn main() -> int {
    var pair: FixedList<int, l::WIDTH> = [1, 2];
    return pair.length();
};
```

`spar check main.spar` exits 1 with `FixedList length is not a compile-time integer: only constants declared in this file can be used in a const initializer` at `l::WIDTH`. `use mod lengths::WIDTH;` and `FixedList<int, WIDTH>` pass the focused const-generic tests and are the current spelling.

## Scope execution cost

The optimized 50,000-iteration benchmark gave a 22.102 ms pooled median for a `scope` tail expression and 15.599 ms for equivalent ordinary local bindings. Reproduce with `cargo build --release` followed by two runs of `taskset -c 7 python3 benches/repl_record.py target/release/spar`; the workload sources and checksums are in that script. Functions containing `scope` use the tree runtime to preserve control-flow signals. The current process-level measurements include startup and compilation, so profiling the runtime path is needed before changing it. See `CORE_REFINEMENT_PERFORMANCE.md` for sample ranges and limits.
