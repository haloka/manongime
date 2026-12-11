use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Live host compute telemetry reported via `imehub` heartbeat and `probe.ping.v1` replies.
/// Stores EMA inference latency in tenths of milliseconds (`ms * 10`) to avoid rounding drift.
pub struct HostComputeTelemetry {
    infer_ms_x10: AtomicU32,
    pub has_neural: AtomicBool,
}

impl HostComputeTelemetry {
    pub const fn new() -> Self {
        Self {
            infer_ms_x10: AtomicU32::new(40),
            has_neural: AtomicBool::new(false),
        }
    }

    pub fn set_benchmark(&self, median_ms: u32, has_neural: bool) {
        let clamped_ms = median_ms.clamp(1, 200);
        self.infer_ms_x10
            .store(clamped_ms.saturating_mul(10), Ordering::Release);
        self.has_neural.store(has_neural, Ordering::Release);
    }

    /// Updates inference latency using EMA: `new = 0.8 * old + 0.2 * sample_ms`, clamped to `1..=200 ms`.
    pub fn record_inference_sample(&self, elapsed_us: u64) {
        let sample_x10 = u32::try_from((elapsed_us / 100).clamp(10, 2_000)).unwrap_or(2_000);
        let mut prev = self.infer_ms_x10.load(Ordering::Acquire);
        loop {
            let next = ((u64::from(prev) * 8 + u64::from(sample_x10) * 2 + 5) / 10)
                .clamp(10, 2_000) as u32;
            match self.infer_ms_x10.compare_exchange_weak(
                prev,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => prev = actual,
            }
        }
    }

    pub fn has_neural_active(&self) -> bool {
        #[cfg(feature = "neural-ort")]
        let model_loaded = crate::PRIMARY_NEURAL.get().is_some();
        #[cfg(not(feature = "neural-ort"))]
        let model_loaded = false;

        let loaded = self.has_neural.load(Ordering::Acquire) || model_loaded;
        if !loaded {
            return false;
        }
        crate::PRIMARY_NEURAL_FORCED.load(Ordering::Relaxed)
            || !ime_preferences::active()
            || ime_preferences::current()
                .preferences
                .general
                .enhanced_model
    }

    pub fn infer_benchmark_ms(&self) -> u32 {
        if !self.has_neural_active() {
            return 1;
        }
        ((self.infer_ms_x10.load(Ordering::Acquire) + 5) / 10).clamp(1, 200)
    }
}

impl Default for HostComputeTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

pub static HOST_COMPUTE_TELEMETRY: HostComputeTelemetry = HostComputeTelemetry::new();

/// Runs a 3-warmup + 5-timed ORT benchmark on a background thread after `PRIMARY_NEURAL` loads
/// so heartbeat and `probe.ping.v1` advertise real host inference latency.
pub fn spawn_primary_neural_benchmark() {
    #[cfg(feature = "neural-ort")]
    {
        use std::thread;
        use std::time::Instant;

        HOST_COMPUTE_TELEMETRY
            .has_neural
            .store(true, Ordering::Release);
        let _ = thread::Builder::new()
            .name("cnime-neural-bench".to_owned())
            .spawn(|| {
                let Some(neural_mtx) = crate::PRIMARY_NEURAL.get() else {
                    return;
                };
                const BENCH_CTX: &str = "今天天气真不错我们一起去";
                const BENCH_CANDS: [&str; 4] = ["公园", "吃饭", "看电影", "散步"];
                let mut samples_ms = Vec::with_capacity(5);
                for round in 0..8 {
                    let started = Instant::now();
                    let ok = neural_mtx.lock().ok().and_then(|mut model| {
                        model
                            .score(
                                BENCH_CTX,
                                &BENCH_CANDS,
                                ime_model_ort::MAX_NEURAL_CONTEXT_TOKENS,
                            )
                            .ok()
                    });
                    if ok.is_none() {
                        return;
                    }
                    if round >= 3 {
                        let ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(200);
                        samples_ms.push(ms.clamp(1, 200));
                    }
                }
                if !samples_ms.is_empty() {
                    samples_ms.sort_unstable();
                    let median = samples_ms[samples_ms.len() / 2];
                    HOST_COMPUTE_TELEMETRY.set_benchmark(median, true);
                }
            });
    }
}
