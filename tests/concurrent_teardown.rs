use hdrhistogram::concurrent::{ConcurrentDoubleHistogram, ResizableConcurrentHistogram};
use hdrhistogram::{DoubleRecorder, FixedRecorder, ResizableRecorder};
use std::{mem, sync::mpsc, thread, time::Duration};

fn assert_teardown_completes(case: &str, teardown: impl FnOnce() + Send + 'static) {
    let (done, completion) = mpsc::channel();
    let worker = thread::spawn(move || {
        teardown();
        done.send(()).unwrap();
    });
    let timeout = Duration::from_secs(if cfg!(miri) { 180 } else { 10 });
    match completion.recv_timeout(timeout) {
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("{case} teardown blocked after mem::forget"),
        _ => worker.join().unwrap(),
    }
}

#[test]
#[cfg_attr(miri, ignore = "forgetting a sample deliberately leaks its detached histogram")]
fn recorder_drops_after_its_sample_is_forgotten() {
    assert_teardown_completes("fixed recorder", || {
        let recorder = FixedRecorder::builder().build().unwrap();
        mem::forget(recorder.begin_interval_sample());
        drop(recorder);
    });
    assert_teardown_completes("resizable recorder", || {
        let recorder = ResizableRecorder::builder().build().unwrap();
        mem::forget(recorder.begin_interval_sample());
        drop(recorder);
    });
    assert_teardown_completes("double recorder", || {
        let recorder = DoubleRecorder::new();
        mem::forget(recorder.begin_interval_sample());
        drop(recorder);
    });
}

#[test]
fn histogram_drops_after_its_read_view_is_forgotten() {
    assert_teardown_completes("resizable histogram", || {
        let histogram = ResizableConcurrentHistogram::builder().build().unwrap();
        mem::forget(histogram.read_view());
        drop(histogram);
    });
    assert_teardown_completes("double histogram", || {
        let histogram = ConcurrentDoubleHistogram::new();
        mem::forget(histogram.read_view());
        drop(histogram);
    });
}
