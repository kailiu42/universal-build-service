//! Bounds worker observations and records sizing metrics for accepted commits.

use metrics::SharedString;
use ubs_model::types::{
    Arch, BuildOutcome, FailureClass, GrantRecord, ResourceTelemetry, TelemetryMetadata,
};
use ubs_proto::worker::v1::ResourceTelemetry as WorkerTelemetry;

const MAX_STAGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub(crate) const MAX_BYTES: u64 = 1 << 50;

pub(crate) fn cleanse(raw: WorkerTelemetry, outcome: &BuildOutcome) -> ResourceTelemetry {
    let duration = |value: Option<u64>| value.filter(|&value| value <= MAX_STAGE_MS);
    let bytes = |value: Option<u64>| value.filter(|&value| value <= MAX_BYTES);
    let pressure = |value: Option<u64>| value.filter(|&value| value <= MAX_STAGE_MS * 1000);
    let metadata = TelemetryMetadata {
        setup_cpu_ms: duration(raw.setup_cpu_ms),
        post_cpu_ms: duration(raw.post_cpu_ms),
        sampling_interval_ms: duration(raw.sample_interval_ms.map(u64::from)),
        sample_count: raw.sample_count.map(u64::from),
        cpu_psi_some_us: pressure(raw.cpu_pressure_us),
        memory_psi_some_us: pressure(raw.memory_pressure_us),
        io_psi_some_us: pressure(raw.io_pressure_us),
        ..TelemetryMetadata::default()
    };
    let failure_class = (*outcome == BuildOutcome::Failed).then(|| {
        if raw.oom_kills.is_some_and(|count| count > 0) {
            FailureClass::MemoryStrong
        } else if raw.disk_evictions.is_some_and(|count| count > 0) {
            FailureClass::DiskStrong
        } else {
            FailureClass::Other
        }
    });
    ResourceTelemetry {
        main_wall_ms: duration(raw.main_wall_ms),
        main_cpu_ms: duration(raw.main_cpu_ms),
        setup_ms: duration(raw.setup_wall_ms),
        post_ms: duration(raw.post_wall_ms),
        working_set_peak: bytes(raw.working_set_peak_bytes),
        memory_peak: bytes(raw.memory_peak_bytes),
        disk_peak: bytes(raw.disk_peak_bytes),
        oom_kills: raw.oom_kills.map(u64::from),
        metadata: (metadata != TelemetryMetadata::default()).then_some(metadata),
        failure_class,
        ..ResourceTelemetry::default()
    }
}

pub(crate) fn record_accepted(arch: &Arch, grant: GrantRecord, sample: Option<&ResourceTelemetry>) {
    let labels = [
        ("pool", SharedString::from(grant.pool)),
        ("arch", SharedString::from(arch.as_str().to_owned())),
        ("recipe_type", SharedString::from(grant.recipe_type)),
    ];
    metrics::histogram!("ubs_dispatcher_build_parallelism_jobs", &labels)
        .record(f64::from(grant.actual.jobs));
    let Some(sample) = sample else {
        return;
    };
    if let Some(usage) = positive(sample.working_set_peak)
        && grant.actual.charged.memory_bytes != 0
    {
        metrics::histogram!("ubs_dispatcher_memory_grant_to_usage_ratio", &labels)
            .record(grant.actual.charged.memory_bytes as f64 / usage);
    }
    if let Some(usage) = positive(sample.disk_peak)
        && grant.actual.charged.disk_bytes != 0
    {
        metrics::histogram!("ubs_dispatcher_disk_grant_to_usage_ratio", &labels)
            .record(grant.actual.charged.disk_bytes as f64 / usage);
    }
}

fn positive(metric: Option<u64>) -> Option<f64> {
    metric.filter(|&value| value > 0).map(|value| value as f64)
}
