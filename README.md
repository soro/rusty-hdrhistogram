# HdrHistogram-Rust

This is a Rust port of HdrHistogram with integer histograms, double histograms,
concurrent recorders, and Java-compatible encoding/log processing support.

I first wrote the largest part of this implementation in 2018 by hand, but ended up not
having the time to really support and extend the library, which wasn't really a priority
for me at the time, since another port existed and I mostly wrote this to learn Rust.
I have now spent some time completing various other parts and overhauling the codebase
using AI tooling, with plenty of careful review.

The Rust versions are consistently as fast or faster than the Java originals, with
slightly improved guarantees in one or two cases. The API is of course slightly
different, as it has to leverage some Rust RAII patterns to be ergonomic and safe.

The library, test suite, and Criterion benchmarks build on stable Rust.

## Quick Start

```rust
use hdrhistogram::Histogram;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut histogram = Histogram::builder()
        .significant_digits(3)
        .highest_trackable_value(60_000)
        .build()?;
    histogram.record_value(42)?;
    histogram.record_value_with_count(1_000, 3)?;

    assert_eq!(histogram.get_total_count(), 4);
    assert!(histogram.get_value_at_percentile(99.0) >= 1_000);

    Ok(())
}
```

`Histogram::builder()` builds the usual `u64` integer histogram. The
`.significant_digits(3)` call keeps roughly three decimal significant digits of
precision. Use
`hdrhistogram::st::HistogramWithCounter::<u32>::builder().significant_digits(3)` when narrower counters are useful.
The `Counter` trait is sealed: only `u32` and `u64` are supported.

## Fast Fixed-Range Histograms

For maximum single-threaded recording performance, reach for a static
fixed-range histogram when the value range is known ahead of time. Static
histograms store the count array directly in the histogram object and encode the
HdrHistogram layout in the type, so recording avoids both the `Vec` allocation
and per-value layout field loads used by the resizable `Histogram`. In the
included benchmarks, the static histogram recording path is usually a flat
~2 ns per recorded value.

```rust
hdrhistogram::static_histogram! {
    type RequestLatencyHistogram = {
        lowest_discernible_value: 1,
        highest_trackable_value: 3_600 * 1_000 * 1_000,
        significant_digits: 3,
    };
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut histogram = RequestLatencyHistogram::new();
    histogram.record_value(42)?;

    Ok(())
}
```

The `static_histogram!` macro computes the required inline count-array length at
compile time and aliases a fully parameterized `st::StaticHistogram`. Invalid
layout parameters fail at compile time. For very large ranges, remember that the
count array is embedded in the value itself; keep large instances boxed or
stored in long-lived owner structs rather than casually copying them around.

## Double Histograms

```rust
use hdrhistogram::DoubleHistogram;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut histogram = DoubleHistogram::new();
    histogram.record_value(1.5)?;
    histogram.record_value_with_count(10.0, 2)?;

    assert_eq!(histogram.get_total_count(), 3);

    for value in histogram.recorded_values() {
        assert!(value.value_iterated_to >= 0.0);
    }

    Ok(())
}
```

`DoubleHistogram` returns an error when a finite value cannot be represented.
`SaturatingDoubleHistogram` clamps slot selection for finite out-of-range
values. Double histograms use an internal integer histogram and automatically
shift their covered range as values move across orders of magnitude. `new()`
uses the built-in defaults; use `builder()` only when configuring precision,
dynamic range, or auto-resize behavior.

## Concurrent Recording

For concurrent writers, prefer recorders over direct concurrent histogram use.
Writers record through a lock-free phaser path, while one reader periodically
begins an interval sample. Phaser epochs are 64-bit on all supported targets,
matching Java and avoiding phase rollover after `2^31` writes on 32-bit systems.

```rust
use hdrhistogram::ResizableRecorder;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let recorder = ResizableRecorder::builder()
        .lowest_discernible_value(1)
        .highest_trackable_value(60_000)
        .significant_digits(3)
        .build()?;

    recorder.record_value(100)?;
    recorder.record_value(200)?;

    let mut sample = recorder.begin_interval_sample();
    assert_eq!(sample.snapshot().get_total_count(), 2);

    recorder.record_value(300)?;
    sample = sample.resample();
    assert_eq!(sample.snapshot().get_total_count(), 1);

    Ok(())
}
```

Available recorder builders include:

- `FixedRecorder::builder()`
- `ResizableRecorder::builder()`
- `SingleWriterRecorder::builder()`
- `DoubleRecorder::builder()`
- `SaturatingDoubleRecorder::builder()`
- `SingleWriterDoubleRecorder::builder()`
- `SaturatingSingleWriterDoubleRecorder::builder()`

The double-valued variants also have infallible default constructors. The
single-writer constructor returns its two handles directly:

```rust
use hdrhistogram::{DoubleRecorder, SingleWriterDoubleRecorder};

let recorder = DoubleRecorder::new();
let (mut writer, mut sampler) = SingleWriterDoubleRecorder::new();
```

The single-writer builders return two unique handles and allocate both backing
histograms up front:

```rust
use hdrhistogram::SingleWriterRecorder;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (mut recorder, mut sampler) = SingleWriterRecorder::builder()
        .significant_digits(3)
        .build()?;

    recorder.record_value(42)?;
    let mut sample = sampler.begin_interval_sample();
    assert_eq!(sample.snapshot().get_total_count(), 1);

    recorder.record_value(84)?;
    sample = sample.resample();
    assert_eq!(sample.snapshot().get_total_count(), 1);
    Ok(())
}
```

`SingleWriterRecorder` and `SingleWriterDoubleRecorder` use plain histogram
storage. Recording requires `&mut` access to the unique writer handle; move the
paired sampler handle to another thread for interval collection. The writer is
not cloneable. The API does not add runtime writer-exclusion checks: bypassing
the ownership contract with unsafe code is unsupported.

Single-writer handoff uses the writer-reader phaser. The sampler swaps its
cleared inactive buffer into the active slot and flips the phase before exposing
the previous active buffer. Dropping a sample returns its buffer to the sampler
for reuse. Auto-resizing buffers retain their capacity independently, so one
buffer may expand again when it next becomes active.

`FixedConcurrentHistogram` corresponds roughly to Java's `AtomicHistogram`.
`ResizableConcurrentHistogram` corresponds roughly to Java's `ConcurrentHistogram`.
`ConcurrentDoubleHistogram` is the concurrent double-valued variant.
Concurrent histogram scan-style iteration is exposed through recorder samples,
snapshots, and captured read views rather than direct live histogram iterators.
The double recorder uses `ConcurrentDoubleHistogram` and the same
`begin_interval_sample().resample()` workflow. Its samples expose a read-only
`ConcurrentDoubleSnapshot`, so sampled interval data can be queried, iterated,
and encoded without exposing recording or reset methods. These frozen snapshots
borrow the sampled buffers without taking structural locks: multiple iterators,
queries, and encoders can coexist. The borrow prevents recycling or dropping
the sample while any of them still uses its data.

Direct concurrent histogram types live under `hdrhistogram::concurrent`:

```rust
use hdrhistogram::concurrent::ConcurrentDoubleHistogram;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let histogram = ConcurrentDoubleHistogram::builder()
        .significant_digits(3)
        .highest_to_lowest_value_ratio(1_024)
        .build()?;

    histogram.record_value(42.0)?;
    assert_eq!(histogram.get_total_count(), 1);

    Ok(())
}
```

Only one interval sample may be active for a recorder at a time. For
single-writer recorders this is enforced by the sample's mutable borrow of its
sampler handle. Holding an interval sample does not stop writers from recording
into the next interval; resampling may wait for writer calls that were already
in flight.

Direct concurrent histograms are intended for shared recording and short-lived
captured read views. Reset-style maintenance is an exclusive operation;
`ConcurrentDoubleHistogram::reset` requires `&mut self`. Use recorders for
reset-after-scrape or interval-sampling workflows.

## Usage Notes

Captured concurrent read views keep backing-array storage and range metadata
stable while the view is alive. That means a long-lived read view can delay
structural changes such as resize or double-histogram range shifts. Keep read
views short-lived, and prefer recorder samples when a stable interval snapshot
is needed.

Captured concurrent read views are structurally stable, but they are not frozen
count snapshots. Writers may continue to update count cells while a view is
alive. Use recorder samples when the encoded or iterated data must represent a
stable interval.

On a live double read view, `get_percentile_at_or_below_value()` computes both
counts from the same scan. The result stays between 0% and 100% even when
writers record during the scan. Frozen snapshots can use their captured total
and scan only through the requested bucket.

Live concurrent read-view iterators are fallible: use `try_next()` and handle
`IterationError::ConcurrentModification` if writers record after the view is
captured.

Adding a concurrent double histogram to itself doubles its counts in place.
Writers can briefly wait while self-add scans the backing arrays.

Concurrent double-histogram `add()` operations do not impose a global lock
order. Opposing additions such as `a.add(&b)` and `b.add(&a)`, or a cycle of
additions involving more histograms, can deadlock: each operation holds a source
read view while recording into its destination, which may need a structural
lock for a range shift or resize. This is an accepted limitation. Externally
serialize cross-histogram additions that could form a cycle, or copy each source
into independent storage and release its live read view before merging. This
limitation concerns cross-histogram addition, not ordinary concurrent recording.

Resizable snapshot equality uses frozen backing-array views without acquiring
structural locks. Comparing two frozen snapshots in opposite directions is safe,
including when their allocated capacities differ.

## Encoding And Logs

The `encoding` module contains Java-compatible V2 binary encoding, compressed
encoding, Base64 helpers, double-histogram framing, histogram log line helpers,
streaming `HistogramLogReader`/`HistogramLogWriter` building blocks, and
histogram log report generation. `HistogramLogScanner` exposes log metadata
without decoding compressed histogram payloads, which is useful for tag
listing, filtering, and inspection.

Feature flags:

- `encoding-compression`: enables compressed V2 encoding.
- `encoding-base64`: enables Base64 helpers, histogram log helpers, report
  generation, and also enables compression.
- `cli`: builds the optional `hdrhistogram` command-line tool and enables
  `encoding-base64`.
- `loom-tests`: enables opt-in loom model tests for the phaser/recorder
  publication protocol.

Capacity planning for V2 encoding lives on `HistogramSettings`:

```rust
use hdrhistogram::Histogram;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let histogram = Histogram::builder()
        .significant_digits(3)
        .highest_trackable_value(60_000)
        .build()?;
    let capacity = histogram.settings().v2_encoding_capacity();
    assert!(capacity > 0);

    Ok(())
}
```

The optional CLI can process Java-compatible histogram logs:

```text
cargo run --features cli --bin hdrhistogram -- log process --input latency.hlog --output latency
cargo run --features cli --bin hdrhistogram -- log tags --input latency.hlog
cargo run --features cli --bin hdrhistogram -- log summary --input latency.hlog --json
cargo run --features cli --bin hdrhistogram -- log inspect --input latency.hlog --json
cargo run --features cli --bin hdrhistogram -- log filter --input latency.hlog --tag warmup --output warmup.hlog
```

Java-style `HistogramLogProcessor` arguments are also accepted at the top level:

```text
cargo run --features cli --bin hdrhistogram -- -csv -i latency.hlog -o latency -outputValueUnitRatio 1000000
```

File outputs are flushed before reporting success. Report configuration is
validated before output files are created or truncated. The CLI rejects existing
output files that alias the input or another report output (including symlinks
and hard links); in-place log processing is not supported. This preflight check
does not protect against another process replacing paths during the command.

Report processing expects intervals ordered by start time. The requested time
range is inclusive; processing stops at the first interval starting after its
end, even if that interval has a different tag. Later records are not read or
validated, matching Java's bounded log processing.

`log filter` copies retained lines verbatim, including high-precision numeric
metadata, headers, comments, whitespace, and original line endings. It scans
metadata for selection without decoding or re-encoding histogram payloads.

## Java Compatibility Notes

The V2 binary encoding and histogram-log formats are intended to be compatible
with Java HdrHistogram. A few edge semantics are worth calling out explicitly:

- Normal log writers retain Java's three-decimal formatting for timestamps,
  durations, and maximum-value metadata. Unlike rewriting through Java's log
  writer, `log filter` preserves the source text and does not round sub-millisecond
  intervals to zero duration.
- Rust histograms use exact integer power-of-two layout math for
  `lowest_discernible_value`. Java HdrHistogram computes the same internal unit
  magnitude through floating-point logarithms, which can round very large
  values just below powers of two into a coarser bucket layout. For typical
  settings such as `lowest_discernible_value: 1`, `1000`, or exact powers of
  two, the layouts match. If you encode histograms with pathological high lower
  bounds such as `2^49 - 1`, prefer this crate's reader and CLI for analysis, or
  choose an exact power-of-two lower bound when Java tooling must consume the
  data.
- Rust double histograms preserve the source `auto_resize` setting in
  `copy_corrected_for_coordinated_omission()`. Java currently creates the
  corrected double-histogram target with auto-resize disabled. Fixed-range Rust
  copies remain fixed and can still return an out-of-range error; auto-resizing
  Rust copies can shift/grow while replaying corrected values.
- Floating-point coordinated-omission correction checks that every synthetic
  sample is strictly smaller than the preceding value. Java's subtraction loop
  can run forever when a positive interval is too small to change the value
  after rounding. Rust returns `RecordError::InvalidExpectedInterval` instead,
  also rejecting NaN and positive-infinite intervals. The actual measurement
  and any earlier synthetic samples remain recorded; correction is not
  transactional. Non-positive intervals still disable correction, as in Java.
  These checks do not affect ordinary recording.
- Double-histogram decoding validates the actual integer backing layout instead
  of reapplying Java's conservative constructor ratio limit. This permits
  round-tripping valid auto-grown histograms whose range exceeds that limit;
  Java may reject these encodings. Overflowing or inconsistent layouts are
  still rejected. Public constructor limits are unchanged;
  constructor-based buffer recreation is not covered by this
  decoding exception.
- Double decoding also rejects unusable floating-point ranges: range bounds and
  conversion ratios/reciprocals must stay finite and positive. Slow range shifts
  validate the proposed range before changing counts or publishing metadata.
  Growth retains unchanged bounds directly, avoiding intermediate scaling that
  could overflow or lose precision.
  Values too small to retain a usable conversion return an out-of-range error
  (or clamp to the retained range under the saturating policy), rather than
  leaving a histogram with an underflowed conversion. Earlier valid shifts may
  remain applied when a later shift fails. These checks run only at decoding
  and cold range-shift boundaries, not on ordinary in-range recording.
- Log readers reject non-finite `StartTime`/`BaseTime` headers and timestamp
  arithmetic overflow, so accepted intervals retain usable absolute/relative
  times and CLI JSON output does not contain `NaN` or infinity.
- Rust avoids a Java double-histogram range-shift bug where the high-side shift
  path can scale the published range twice. This preserves the pre-shift value
  mapping instead of matching Java's current corrupting edge behavior.
- HdrHistogram allocates count storage in bucket-sized chunks, so the allocated
  array can sometimes record values above the configured
  `highest_trackable_value`. Calling `resize(x)` with a value that already fits
  in the current allocation may be treated as a fast no-op; `settings()` and
  encoded headers can continue to report the earlier configured high value even
  though the backing storage can represent `x`.
- Java integer histograms use positive signed `long` values, so Java-compatible
  data should keep recorded values and `highest_trackable_value` at or below
  `i64::MAX`. This crate exposes `u64` integer histograms and can build
  Rust-only ranges above that limit, but some top-bucket helper math uses the
  Java-style unchecked arithmetic shape for speed. Avoid percentile, equivalent
  range, and aggregate helper queries in the extreme top `u64` range unless the
  data will stay below the Java-compatible signed range.
- Zero-count records follow the Java-style mutation path. Calling
  `record_value_with_count(value, 0)` can update range/min/max tracking even
  though the total count does not increase.
- Subtraction can partially modify counts before reporting an insufficient
  bucket count, following Java's fused validation/subtraction approach. Rust
  repairs total/min/max tracking on this error path so the remaining histogram
  stays internally consistent; subtraction is not transactional.
- Decoding rejects normalizing index offsets that are not aligned to a
  half-bucket. Valid range shifts always preserve this alignment; rejecting
  malformed offsets at the input boundary keeps internal indexing unchecked.
- Compressed decoding requires a complete zlib stream with a valid checksum and
  exactly one histogram payload. Truncated trailers, extra inflated bytes, and
  trailing compressed data inside the declared frame are rejected. Java may
  accept truncated or padded streams because it stops after inflating the
  expected payload without requiring stream completion. Valid Java encodings
  remain supported. Decompression output stays bounded by the validated
  histogram layout/payload length; arbitrary padding is not drained.
- Unlike Java, adding a newly constructed or reset empty histogram leaves the
  destination's count and range tracking unchanged, and resetting a histogram
  restores an exact empty max value of zero. Java's compatible-layout `add()`
  and `reset()` paths fold the empty max sentinel through the unit-magnitude
  mask, so histograms with `lowest_discernible_value > 1` can spuriously report
  a non-zero max.
- A zero-only histogram with `lowest_discernible_value > 1` can report the
  highest equivalent value of zero as max after decode or metadata
  recalculation, matching Java's edge behavior. Avoid relying on max-value
  metadata for zero-only histograms with coarse lowest-discernible values.
- Bucket counts, total counts, equivalent-value helpers, and iterator aggregate
  math use unchecked HdrHistogram-style arithmetic for speed. Histograms near
  the top `u64` bucket or with extreme `value * count` products can overflow
  helper calculations, which may panic in debug builds.

## API Shape

The crate keeps many Java-style method names such as `record_value` and
`get_value_at_percentile` to make HdrHistogram behavior recognizable. Common
types are re-exported at the crate root for Rust-style imports:

```rust
use hdrhistogram::{
    DoubleHistogram, DoubleRecorder, FixedRecorder, Histogram, HistogramSettings,
    ResizableRecorder, SingleWriterDoubleRecorder, SingleWriterDoubleSampler,
    SingleWriterRecorder, SingleWriterSampler,
};
```

Lower-level implementation modules such as the phaser, backing arrays, iterator
strategies, and internal construction hooks are hidden. Most applications
should use `Histogram`, `DoubleHistogram`, and the recorder types. Concurrent
histogram, builder, policy, snapshot, and read-view types remain available from
the `st` and `concurrent` modules when needed.

The ordinary floating-point names are aliases using throwing overflow behavior;
the corresponding `Saturating*` aliases select saturating behavior. Both sets of
aliases support the same `new()` and `builder()` calls without policy type
annotations. Lower-level `*WithPolicy` types remain available from the `st` and
`concurrent` modules for generic library code, but the built-in policies cover
the two distinct behaviors supported by this crate.

## Iteration

Integer histograms, double histograms, recorder samples, concurrent snapshots,
and captured concurrent read views expose percentile, linear, logarithmic,
all-values, and recorded-values iterators:

```rust
use hdrhistogram::Histogram;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut histogram = Histogram::builder()
        .significant_digits(3)
        .highest_trackable_value(60_000)
        .build()?;
    histogram.record_value(10)?;

    for value in histogram.recorded_values() {
        assert!(value.count_at_value_iterated_to > 0);
    }

    Ok(())
}
```

Direct live concurrent histograms intentionally do not expose infallible scan
iterators. Take a recorder sample or captured read view first.

Integer linear bucket widths and logarithmic first-bucket widths use
`std::num::NonZeroU64`. Percentile ticks per half-distance use `NonZeroU32`,
including in report configuration. These requirements apply to histogram
helpers, iterator constructors, and `reset()` across snapshots and read views.
Validate dynamic configuration once with `NonZeroU64::try_from(width)?` or
`NonZeroU32::try_from(ticks)?`; zero cannot then reach the iterator. Counts,
correction intervals, and shift amounts retain their existing zero semantics.

Logarithmic bases must be finite and strictly greater than `1`. Double bucket
widths must be finite and positive, and fit after conversion to integer units;
positive sub-unit widths round up to one. Integer logarithmic iterators and
double linear/logarithmic iterators return `Result<_, IterationError>` from
construction and reset. Invalid parameters return `InvalidBucketWidth` or
`InvalidLogBase`, and an invalid reset leaves the iterator unchanged. Validation
adds no per-step iteration checks and does not affect recording. For example:

```rust
use hdrhistogram::Histogram;
use std::num::{NonZeroU32, NonZeroU64};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let histogram = Histogram::builder().build()?;
    let width = NonZeroU64::try_from(10_u64)?;
    let ticks = NonZeroU32::try_from(5_u32)?;
    let _linear = histogram.linear_bucket_values(width);
    let _percentiles = histogram.percentiles(ticks);
    let values = histogram.logarithmic_bucket_values(width, 2.0)?;
    for value in values {
        // Export this bucket.
        let _count = value.count_added_in_this_iteration_step;
    }
    Ok(())
}
```

## Performance Snapshot

These are example single-thread Criterion timings from this machine, meant as
ballpark guidance rather than a portability guarantee:

- CPU: AMD Ryzen 7 6800H with Radeon Graphics
- Linux CPU governor: `performance`
- Command shape: `cargo bench --bench record -- <record-path-filter>`
- Criterion settings: 30 samples, 1 second warm-up, 3 seconds measurement

| Benchmark | Middle estimate |
| --- | ---: |
| `Histogram::record_value` | 2.46 ns |
| `FixedConcurrentHistogram::record_value` | 3.48 ns |
| `SingleWriterRecorder::record_value` | 3.62 ns |
| `ResizableConcurrentHistogram::record_value` | 6.94 ns |
| `FixedRecorder::record_value` | 6.99 ns |
| `ResizableRecorder::record_value` | 10.56 ns |
| `DoubleHistogram::record_value` | 4.75 ns |
| `ConcurrentDoubleHistogram::record_value` | 7.18 ns |
| `SingleWriterDoubleRecorder::record_value` | 5.72 ns |
| `DoubleRecorder::record_value` | 10.58 ns |

Recorder paths trade a little more writer-side overhead for cheap interval
sampling. The single-writer recorders are intended for the common case where one
thread owns recording and another thread samples.

The phaser-only single-writer refactor measured about 7.4% slower for integer
recording and 6.1% slower for double recording than the previous CAS-based
published snapshot. These figures use the same 30-sample, one-second warm-up,
three-second measurement command shape described above. Quick validation also
measured integer counted recording at 3.62 ns, coordinated-omission recording
at 32.0 ns, periodic sampling every 1,024 records at 5.76 ns per record, and
sampling against a continuously active writer at 2.34 µs. The corresponding
double counted and coordinated-omission paths measured 8.28 ns and 94.7 ns.
