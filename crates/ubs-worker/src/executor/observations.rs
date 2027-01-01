//! Accumulate validated builder samples independently of the recipe's log.

use ubs_proto::{
    builder::v1::{Phase, Sample, SampleKind},
    worker::v1::ResourceTelemetry,
};

#[derive(Default)]
pub(crate) struct Observations {
    telemetry: ResourceTelemetry,
    build: Option<Measurement>,
    check: Option<Measurement>,
}

struct Measurement {
    elapsed: Option<u64>,
    cpu: Option<u64>,
}

impl Measurement {
    fn since(&self, start: &Self) -> (Option<u64>, Option<u64>) {
        let elapsed = start
            .elapsed
            .zip(self.elapsed)
            .and_then(|(start, end)| end.checked_sub(start));
        let cpu = start
            .cpu
            .zip(self.cpu)
            .and_then(|(start, end)| end.checked_sub(start))
            .map(|usec| usec / 1000);
        (elapsed, cpu)
    }
}

impl Observations {
    pub(crate) fn record(&mut self, sample: &Sample) -> &ResourceTelemetry {
        let telemetry = &mut self.telemetry;
        telemetry.memory_peak_bytes = telemetry.memory_peak_bytes.max(sample.memory_peak_bytes);
        telemetry.working_set_peak_bytes = telemetry
            .working_set_peak_bytes
            .max(sample.memory_working_set_bytes);
        telemetry.disk_peak_bytes = telemetry.disk_peak_bytes.max(sample.root_used_peak_bytes);
        // oom_events is not oom_kills. The latter is already a run-local delta
        // from the dedicated build cgroup.
        telemetry.oom_kills = telemetry.oom_kills.max(
            sample
                .oom_kills
                .and_then(|count| u32::try_from(count).ok())
                .filter(|&count| count > 0),
        );
        if let Some(psi) = &sample.psi {
            telemetry.cpu_pressure_us = telemetry
                .cpu_pressure_us
                .max(psi.cpu.and_then(|cpu| cpu.some_usec));
            telemetry.memory_pressure_us = telemetry
                .memory_pressure_us
                .max(psi.memory.and_then(|memory| memory.some_usec));
            telemetry.io_pressure_us = telemetry
                .io_pressure_us
                .max(psi.io.and_then(|io| io.some_usec));
        }
        let point = Measurement {
            elapsed: sample.elapsed_millis,
            cpu: sample.cpu_usage_usec,
        };
        match (sample.kind(), sample.phase()) {
            (SampleKind::PhaseBoundary, Phase::Build) => {
                telemetry.setup_wall_ms = point.elapsed;
                telemetry.setup_cpu_ms = point.cpu.map(|usec| usec / 1000);
                self.build = Some(point);
            }
            (SampleKind::PhaseBoundary, Phase::Check) => {
                if let Some(build) = &self.build {
                    (telemetry.main_wall_ms, telemetry.main_cpu_ms) = point.since(build);
                }
                self.check = Some(point);
            }
            (SampleKind::Final, _) => {
                if let Some(check) = &self.check {
                    (telemetry.post_wall_ms, telemetry.post_cpu_ms) = point.since(check);
                } else if let Some(build) = &self.build {
                    (telemetry.main_wall_ms, telemetry.main_cpu_ms) = point.since(build);
                }
            }
            _ => {}
        }
        telemetry.sample_count = Some(telemetry.sample_count.unwrap_or_default().saturating_add(1));
        telemetry
    }

    pub(crate) fn oom_kill_observed(&self) -> bool {
        self.telemetry.oom_kills.is_some()
    }

    pub(crate) fn into_telemetry(self) -> Option<ResourceTelemetry> {
        self.telemetry.sample_count.map(|_| self.telemetry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_sample_preserves_failed_main_time_without_inventing_cpu_or_post_time() {
        let mut samples = Observations::default();
        samples.record(&Sample {
            kind: SampleKind::PhaseBoundary.into(),
            phase: Some(Phase::Build.into()),
            elapsed_millis: Some(40),
            ..Sample::default()
        });
        let telemetry = samples.record(&Sample {
            kind: SampleKind::Final.into(),
            phase: Some(Phase::Build.into()),
            elapsed_millis: Some(75),
            cpu_usage_usec: Some(10_000),
            ..Sample::default()
        });
        assert_eq!(telemetry.setup_wall_ms, Some(40));
        assert_eq!(telemetry.main_wall_ms, Some(35));
        assert_eq!(telemetry.main_cpu_ms, None);
        assert_eq!(telemetry.post_wall_ms, None);
    }
}
